//! Provider-aware AI chat service client with cross-platform SSE streaming.
use nostrblue_protocol::CompactSortExt;
use crate::platform::http::{http_client, is_proxy_active, read_response_bytes_bounded};
#[cfg(not(target_arch = "wasm32"))]
use crate::platform::http::streaming_http_client;
use crate::services::ppq::PpqChatOptions;
use crate::stores::ai_provider_store::{AiProviderConfig, AiProviderKind, ProviderAuth};
use reqwest::{Method, Response, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::rc::Rc;
use url::Url;

const AI_REQUEST_TIMEOUT_SECS: u64 = 120;
const MAX_CHAT_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_MODELS_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    User,
    Assistant,
    System,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: ChatMessageContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StreamOptions {
    pub include_usage: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<ToolDefinition>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugins: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pii_redaction: Option<bool>,
}

impl ChatCompletionRequest {
    pub fn new(
        model: String,
        messages: Vec<ChatMessage>,
        tools: Option<Vec<ToolDefinition>>,
    ) -> Self {
        Self {
            model,
            messages,
            tools,
            stream: None,
            stream_options: None,
            plugins: None,
            provider: None,
            pii_redaction: None,
        }
    }

    /// Apply PPQ-specific composer toolbar flags (Web Search, ZDR, PII
    /// redaction, Auto-Route). No-op for non-PPQ providers.
    pub fn apply_ppq_options(mut self, provider: &AiProviderConfig, opts: &PpqChatOptions) -> Self {
        if provider.provider_kind != AiProviderKind::Ppq {
            return self;
        }
        if opts.web_search {
            self.plugins = Some(vec![json!({ "id": "web" })]);
        }
        if opts.zdr {
            self.provider = Some(json!({ "zdr": true }));
        }
        if opts.pii_redaction {
            self.pii_redaction = Some(true);
        }
        if opts.auto_route {
            self.model = "auto".to_string();
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ChatMessageContent {
    Text(String),
    Parts(Vec<ChatMessagePart>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatMessagePart {
    Text { text: String },
    ImageUrl { image_url: ChatImageUrl },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatImageUrl {
    pub url: String,
}

/// Normalized token usage metadata across OpenAI-compatible and Anthropic dialects.
///
/// Dialect invariant:
/// - OpenAI / OpenRouter / DeepSeek / Routstr `prompt_tokens` already includes cached tokens.
/// - Anthropic `input_tokens` excludes `cache_read_input_tokens` and `cache_creation_input_tokens`,
///   so normalized `prompt_tokens = input_tokens + cache_read_input_tokens + cache_creation_input_tokens`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_creation_tokens: Option<u64>,
}

impl TokenUsage {
    /// Parse an OpenAI / OpenRouter / DeepSeek / Routstr `usage` JSON object.
    /// Treats `prompt_tokens` as already inclusive of any cached prompt tokens.
    pub fn from_openai_value(value: &Value) -> Option<Self> {
        let obj = value.as_object()?;
        let prompt_raw = obj
            .get("prompt_tokens")
            .or_else(|| obj.get("input_tokens"))
            .and_then(Value::as_u64);
        let completion_raw = obj
            .get("completion_tokens")
            .or_else(|| obj.get("output_tokens"))
            .and_then(Value::as_u64);
        let total_raw = obj.get("total_tokens").and_then(Value::as_u64);
        if prompt_raw.is_none() && completion_raw.is_none() && total_raw.is_none() {
            return None;
        }
        let prompt_tokens = prompt_raw.unwrap_or(0);
        let completion_tokens = completion_raw.unwrap_or(0);
        let total_tokens =
            total_raw.unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));
        let cached_tokens = obj
            .get("prompt_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| obj.get("prompt_cache_hit_tokens").and_then(Value::as_u64))
            .filter(|&n| n > 0);
        let cache_creation_tokens = obj
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0);
        Some(Self {
            prompt_tokens,
            completion_tokens,
            total_tokens,
            cached_tokens,
            cache_creation_tokens,
        })
    }

    /// Normalize Anthropic usage fields (`input_tokens` excludes cache tokens,
    /// so total prompt tokens = `input + cache_read + cache_creation`).
    pub fn from_anthropic_parts(
        input_tokens: u64,
        cache_read_input_tokens: u64,
        cache_creation_input_tokens: u64,
        output_tokens: u64,
    ) -> Self {
        let prompt_tokens = input_tokens
            .saturating_add(cache_read_input_tokens)
            .saturating_add(cache_creation_input_tokens);
        let total_tokens = prompt_tokens.saturating_add(output_tokens);
        Self {
            prompt_tokens,
            completion_tokens: output_tokens,
            total_tokens,
            cached_tokens: (cache_read_input_tokens > 0).then_some(cache_read_input_tokens),
            cache_creation_tokens: (cache_creation_input_tokens > 0)
                .then_some(cache_creation_input_tokens),
        }
    }
}

/// Optional provider response metadata headers (`x-routstr-request-id` and
/// optional `x-cashu` refund token, both CORS-exposed by Routstr).
///
/// Manual `Debug` redacts `cashu_refund_token` so bearer ecash never leaks into logs.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProviderResponseMeta {
    pub routstr_request_id: Option<String>,
    pub cashu_refund_token: Option<String>,
}

impl std::fmt::Debug for ProviderResponseMeta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderResponseMeta")
            .field("routstr_request_id", &self.routstr_request_id)
            .field(
                "cashu_refund_token",
                &self.cashu_refund_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

fn deserialize_openai_usage<'de, D>(deserializer: D) -> Result<Option<TokenUsage>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<Value>::deserialize(deserializer)?;
    Ok(opt.as_ref().and_then(TokenUsage::from_openai_value))
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatCompletionResponse {
    pub choices: Vec<ChatCompletionChoice>,
    #[serde(default, deserialize_with = "deserialize_openai_usage")]
    pub usage: Option<TokenUsage>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatCompletionChoice {
    pub message: AssistantMessage,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssistantMessage {
    #[serde(default)]
    pub content: Option<AssistantContent>,
    #[serde(default)]
    pub reasoning_content: Option<String>,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum AssistantContent {
    Text(String),
    Parts(Vec<AssistantContentPart>),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AssistantContentPart {
    Text { text: String },
    ImageUrl { image_url: ChatImageUrl },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDefinition {
    #[serde(rename = "type")]
    pub tool_type: String,
    pub function: ToolFunction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFunction {
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

fn default_function_tool_type() -> String {
    "function".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type", default = "default_function_tool_type")]
    pub call_type: String,
    pub function: ToolCallFunction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallFunction {
    pub name: String,
    pub arguments: String,
}

/// Incremental delta yielded during SSE streaming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDelta {
    Text(String),
    Reasoning(String),
    ToolCallStarted(String),
}

/// Final assembled result of a streamed chat completion.
#[derive(Debug, Clone)]
pub struct StreamedChatCompletion {
    pub response: ChatCompletionResponse,
    pub reasoning: Option<String>,
    pub usage: Option<TokenUsage>,
    pub response_meta: ProviderResponseMeta,
    pub cancelled: bool,
}

type CancelCallback = Box<dyn FnOnce()>;

/// Cross-platform stream cancellation trigger (aborts the active HTTP/fetch
/// stream immediately when the user presses Stop or navigates away).
#[derive(Clone, Default)]
pub struct StreamCancelHandle {
    inner: Rc<RefCell<Option<CancelCallback>>>,
}

impl StreamCancelHandle {
    pub fn new() -> Self {
        Self::default()
    }

    fn set_canceller(&self, f: impl FnOnce() + 'static) {
        *self.inner.borrow_mut() = Some(Box::new(f));
    }

    pub fn cancel(&self) {
        if let Some(f) = self.inner.borrow_mut().take() {
            f();
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct AnthropicMessagesRequest {
    model: String,
    messages: Vec<AnthropicMessage>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<AnthropicToolDef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "lowercase", tag = "role")]
enum AnthropicMessage {
    User { content: Value },
    Assistant { content: Value },
}

#[derive(Debug, Clone, Serialize)]
struct AnthropicToolDef {
    name: String,
    description: String,
    input_schema: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct AnthropicWireUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicMessagesResponse {
    content: Vec<AnthropicContentBlock>,
    #[serde(default)]
    usage: Option<AnthropicWireUsage>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type")]
enum AnthropicContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking { thinking: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicModelsResponse {
    data: Vec<AnthropicModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicModel {
    id: String,
    #[serde(default)]
    display_name: String,
    #[serde(default)]
    capabilities: Option<AnthropicModelCapabilities>,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicModelCapabilities {
    #[serde(default)]
    image_input: Option<AnthropicCapabilitySupport>,
}

#[derive(Debug, Clone, Deserialize)]
struct AnthropicCapabilitySupport {
    #[serde(default)]
    supported: bool,
}

/// Model-aware `max_tokens` for Anthropic Messages API so legacy Claude 3.0
/// models (4096 cap) never fail with HTTP 400 while Claude 3.5/4+ keep 8192.
fn anthropic_max_tokens_for_model(model_id: &str) -> u32 {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("claude-2")
        || lower.contains("claude-instant")
        || (lower.contains("claude-3-")
            && !lower.contains("claude-3-5")
            && !lower.contains("claude-3-7")
            && !lower.contains("claude-3.5")
            && !lower.contains("claude-3.7"))
    {
        4096
    } else {
        8192
    }
}

fn value_to_anthropic_blocks(val: Value) -> Vec<Value> {
    match val {
        Value::Array(arr) => arr,
        Value::String(s) if !s.is_empty() => vec![json!({"type": "text", "text": s})],
        Value::String(_) => Vec::new(),
        other => vec![other],
    }
}

fn push_anthropic_message(messages: &mut Vec<AnthropicMessage>, next: AnthropicMessage) {
    match (messages.last_mut(), next) {
        (
            Some(AnthropicMessage::User { content: prev }),
            AnthropicMessage::User { content: incoming },
        ) => {
            let mut merged = value_to_anthropic_blocks(std::mem::replace(prev, Value::Null));
            merged.extend(value_to_anthropic_blocks(incoming));
            *prev = Value::Array(merged);
        }
        (
            Some(AnthropicMessage::Assistant { content: prev }),
            AnthropicMessage::Assistant { content: incoming },
        ) => {
            let mut merged = value_to_anthropic_blocks(std::mem::replace(prev, Value::Null));
            merged.extend(value_to_anthropic_blocks(incoming));
            *prev = Value::Array(merged);
        }
        (_, msg) => messages.push(msg),
    }
}

fn convert_to_anthropic_request(request: &ChatCompletionRequest) -> AnthropicMessagesRequest {
    let mut system_parts: Vec<String> = Vec::new();
    let mut messages: Vec<AnthropicMessage> = Vec::new();

    for msg in &request.messages {
        match msg.role {
            ChatRole::System => {
                let text = extract_text_content(&msg.content);
                if !text.trim().is_empty() {
                    system_parts.push(text);
                }
            }
            ChatRole::User => {
                let content = convert_user_content(&msg.content, &msg.tool_call_id);
                push_anthropic_message(&mut messages, AnthropicMessage::User { content });
            }
            ChatRole::Assistant => {
                let content = convert_assistant_content(&msg.content, &msg.tool_calls);
                push_anthropic_message(&mut messages, AnthropicMessage::Assistant { content });
            }
            ChatRole::Tool => {
                if let Some(tool_call_id) = &msg.tool_call_id {
                    let tool_result_content = extract_text_content(&msg.content);
                    let block = json!({
                        "type": "tool_result",
                        "tool_use_id": tool_call_id,
                        "content": tool_result_content
                    });
                    push_anthropic_message(
                        &mut messages,
                        AnthropicMessage::User {
                            content: Value::Array(vec![block]),
                        },
                    );
                }
            }
        }
    }

    let system_prompt = if system_parts.is_empty() {
        None
    } else {
        Some(system_parts.join("\n\n"))
    };

    let anthropic_tools = request.tools.as_ref().map(|tools| {
        tools
            .iter()
            .map(|t| AnthropicToolDef {
                name: t.function.name.clone(),
                description: t.function.description.clone(),
                input_schema: t.function.parameters.clone(),
            })
            .collect::<Vec<_>>()
    });

    AnthropicMessagesRequest {
        model: request.model.clone(),
        messages,
        max_tokens: anthropic_max_tokens_for_model(&request.model),
        system: system_prompt,
        tools: anthropic_tools,
        stream: request.stream,
    }
}

/// Convert an OpenAI-style `image_url` into an Anthropic `image` content block,
/// properly emitting `source.type = "base64"` for raster `data:` URIs.
fn convert_image_url_to_anthropic_block(url: &str) -> Value {
    let trimmed = url.trim();
    if is_allowed_image_data_url(trimmed)
        && let Some(rest) = trimmed.strip_prefix("data:")
        && let Some((meta, data)) = rest.split_once(',')
        && let Some(mime) = meta.strip_suffix(";base64")
    {
        return json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": mime,
                "data": data,
            }
        });
    }
    json!({
        "type": "image",
        "source": {
            "type": "url",
            "url": trimmed
        }
    })
}

fn convert_user_content(content: &ChatMessageContent, tool_call_id: &Option<String>) -> Value {
    if let ChatMessageContent::Parts(parts) = content {
        let blocks: Vec<Value> = parts
            .iter()
            .map(|part| match part {
                ChatMessagePart::Text { text } => {
                    json!({"type": "text", "text": text})
                }
                ChatMessagePart::ImageUrl { image_url } => {
                    convert_image_url_to_anthropic_block(&image_url.url)
                }
            })
            .collect();
        Value::Array(blocks)
    } else {
        let text = extract_text_content(content);
        if tool_call_id.is_some() {
            json!([{"type": "text", "text": text}])
        } else {
            json!(text)
        }
    }
}

fn convert_assistant_content(
    content: &ChatMessageContent,
    tool_calls: &Option<Vec<ToolCall>>,
) -> Value {
    let mut blocks = Vec::new();

    let text = extract_text_content(content);
    if !text.is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }

    if let Some(calls) = tool_calls {
        for tc in calls {
            let input: Value =
                serde_json::from_str(&tc.function.arguments).unwrap_or_else(|_| json!({}));
            blocks.push(json!({
                "type": "tool_use",
                "id": tc.id,
                "name": tc.function.name,
                "input": input
            }));
        }
    }

    if blocks.is_empty() {
        json!("")
    } else if blocks.len() == 1 && tool_calls.is_none() {
        json!(text)
    } else {
        Value::Array(blocks)
    }
}

fn extract_text_content(content: &ChatMessageContent) -> String {
    match content {
        ChatMessageContent::Text(text) => text.clone(),
        ChatMessageContent::Parts(parts) => parts
            .iter()
            .filter_map(|p| match p {
                ChatMessagePart::Text { text } => Some(text.as_str()),
                ChatMessagePart::ImageUrl { .. } => None,
            })
            .collect::<Vec<_>>()
            .join(""),
    }
}

fn parse_anthropic_response(response: AnthropicMessagesResponse) -> ChatCompletionResponse {
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    let mut tool_calls = Vec::new();

    for block in &response.content {
        match block {
            AnthropicContentBlock::Text { text } => text_parts.push(text.clone()),
            AnthropicContentBlock::Thinking { thinking } => {
                if !thinking.is_empty() {
                    thinking_parts.push(thinking.clone());
                }
            }
            AnthropicContentBlock::ToolUse { id, name, input } => {
                tool_calls.push(ToolCall {
                    id: id.clone(),
                    call_type: default_function_tool_type(),
                    function: ToolCallFunction {
                        name: name.clone(),
                        arguments: serde_json::to_string(input)
                            .unwrap_or_else(|_| "{}".to_string()),
                    },
                });
            }
            AnthropicContentBlock::Unknown => {}
        }
    }

    let content_str = text_parts.join("");
    let reasoning = (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n"));
    let assistant_message = AssistantMessage {
        content: if content_str.is_empty() && tool_calls.is_empty() {
            None
        } else {
            Some(AssistantContent::Text(content_str))
        },
        reasoning_content: reasoning,
        tool_calls,
    };

    let usage = response.usage.and_then(|u| {
        if u.input_tokens.is_none()
            && u.output_tokens.is_none()
            && u.cache_read_input_tokens.is_none()
            && u.cache_creation_input_tokens.is_none()
        {
            None
        } else {
            Some(TokenUsage::from_anthropic_parts(
                u.input_tokens.unwrap_or(0),
                u.cache_read_input_tokens.unwrap_or(0),
                u.cache_creation_input_tokens.unwrap_or(0),
                u.output_tokens.unwrap_or(0),
            ))
        }
    });

    ChatCompletionResponse {
        choices: vec![ChatCompletionChoice {
            message: assistant_message,
        }],
        usage,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelPricingUnit {
    #[default]
    Unknown,
    Free,
    UsdPerMillion,
    SatsPerMillion,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChatModel {
    pub id: String,
    pub name: String,
    pub description: String,
    pub kind: ChatModelKind,
    pub supports_image_input: bool,
    pub supports_reasoning: bool,
    pub context_length: Option<u32>,
    pub max_completion_tokens: Option<u32>,
    pub total_cost: Option<f64>,
    pub prompt_cost_per_million: Option<f64>,
    pub completion_cost_per_million: Option<f64>,
    pub pricing_unit: ModelPricingUnit,
}

impl ChatModel {
    /// Compute effective input token budget (`context_length - max_completion_tokens`,
    /// capping completion headroom at half the context window so small models retain
    /// input room).
    pub fn effective_input_token_budget(&self) -> usize {
        const DEFAULT_CONTEXT_TOKENS: u32 = 32_768;
        const DEFAULT_COMPLETION_HEADROOM: u32 = 4_096;
        const MIN_INPUT_BUDGET: u32 = 1_024;
        let ctx = self.context_length.unwrap_or(DEFAULT_CONTEXT_TOKENS);
        let headroom = self
            .max_completion_tokens
            .unwrap_or(DEFAULT_COMPLETION_HEADROOM)
            .min(ctx / 2);
        ctx.saturating_sub(headroom).max(MIN_INPUT_BUDGET) as usize
    }
    pub fn formatted_price_badge(&self) -> Option<String> {
        match self.pricing_unit {
            ModelPricingUnit::Free => Some("FREE".to_string()),
            ModelPricingUnit::UsdPerMillion => {
                let p = self.prompt_cost_per_million?;
                let c = self.completion_cost_per_million.unwrap_or(p);
                if p <= 0.0 && c <= 0.0 {
                    Some("FREE".to_string())
                } else {
                    Some(format!("${:.2} / ${:.2} per 1M", p, c))
                }
            }
            ModelPricingUnit::SatsPerMillion => {
                let p = self.prompt_cost_per_million?;
                let c = self.completion_cost_per_million.unwrap_or(p);
                if p <= 0.0 && c <= 0.0 {
                    Some("FREE".to_string())
                } else {
                    Some(format!("{:.0} / {:.0} sats/1M", p, c))
                }
            }
            ModelPricingUnit::Unknown => {
                if self.total_cost == Some(0.0) {
                    Some("FREE".to_string())
                } else {
                    None
                }
            }
        }
    }

    pub fn formatted_context_badge(&self) -> Option<String> {
        let ctx = self.context_length?;
        if ctx >= 1_000_000 {
            Some(format!("{:.1}M ctx", ctx as f64 / 1_000_000.0))
        } else if ctx >= 1_000 {
            Some(format!("{}K ctx", ctx / 1_000))
        } else {
            Some(format!("{ctx} ctx"))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatModelKind {
    Chat,
    Image,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<WireModel>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct WireModelArchitecture {
    #[serde(default)]
    modality: Option<String>,
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
    #[serde(default)]
    #[allow(dead_code)]
    output_modalities: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct WireTopProvider {
    #[serde(default)]
    context_length: Option<u32>,
    #[serde(default)]
    max_completion_tokens: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
struct WireModel {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    #[serde(rename = "type")]
    model_type: String,
    #[serde(default)]
    image_input: Option<bool>,
    #[serde(default)]
    capabilities: Option<Vec<String>>,
    #[serde(default)]
    input_modalities: Option<Vec<String>>,
    #[serde(default)]
    architecture: Option<WireModelArchitecture>,
    #[serde(default)]
    supported_parameters: Option<Vec<String>>,
    #[serde(default)]
    context_length: Option<u32>,
    #[serde(default)]
    context_window: Option<u32>,
    #[serde(default)]
    max_completion_tokens: Option<u32>,
    #[serde(default)]
    top_provider: Option<WireTopProvider>,
    #[serde(default)]
    pricing: Option<Value>,
    #[serde(default)]
    sats_pricing: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImageGenerationRequest {
    pub model: String,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ImageGenerationResponse {
    pub images: Vec<GeneratedImage>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct GeneratedImage {
    pub url: String,
}

fn default_model_entry(model_id: &str) -> ChatModel {
    ChatModel {
        id: model_id.to_string(),
        name: model_id.to_string(),
        description: String::new(),
        kind: ChatModelKind::Chat,
        supports_image_input: false,
        supports_reasoning: model_id_looks_reasoning(model_id),
        context_length: None,
        max_completion_tokens: None,
        total_cost: None,
        prompt_cost_per_million: None,
        completion_cost_per_million: None,
        pricing_unit: ModelPricingUnit::Unknown,
    }
}

/// Ensure a configured `default_model` is included in the discovered model list
/// without suppressing model discovery.
pub(crate) fn merge_default_model(models: &mut Vec<ChatModel>, default_model: Option<&str>) {
    let Some(model_id) = default_model.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    if !models.iter().any(|m| m.id == model_id) {
        models.insert(0, default_model_entry(model_id));
    }
}

pub async fn get_available_models(provider: &AiProviderConfig) -> Result<Vec<ChatModel>, String> {
    let discovered = if provider.provider_kind == AiProviderKind::Anthropic {
        fetch_anthropic_models(provider).await
    } else {
        fetch_models_from_endpoint(provider, "models").await
    };

    let mut models = match discovered {
        Ok(list) => list,
        Err(err) => {
            if let Some(ref model_id) = provider.default_model {
                let trimmed = model_id.trim();
                if !trimmed.is_empty() {
                    return Ok(vec![default_model_entry(trimmed)]);
                }
            }
            return Err(err);
        }
    };

    if provider.provider_kind == AiProviderKind::Ppq {
        match fetch_models_from_endpoint(provider, "models?type=image").await {
            Ok(mut image_models) => models.append(&mut image_models),
            Err(err) if err.starts_with("404:") => {}
            Err(err) => {
                log::warn!(
                    "Failed to fetch PPQ image models: {}",
                    err.trim_start_matches("request_failed:").trim()
                );
            }
        }
    }
    sort_and_dedup_models(&mut models);
    merge_default_model(&mut models, provider.default_model.as_deref());
    Ok(models)
}

/// Test provider connectivity by fetching available models (used by AI Settings
/// `"Test Connection"` action).
pub async fn test_provider_connection(provider: &AiProviderConfig) -> Result<usize, String> {
    validate_provider_base_url(&provider.base_url)?;
    let models = if provider.provider_kind == AiProviderKind::Anthropic {
        fetch_anthropic_models(provider).await?
    } else {
        fetch_models_from_endpoint(provider, "models").await?
    };
    Ok(models.len())
}

fn extract_reqwest_response_meta(headers: &reqwest::header::HeaderMap) -> ProviderResponseMeta {
    let routstr_request_id = headers
        .get("x-routstr-request-id")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cashu_refund_token = headers
        .get("x-cashu")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    ProviderResponseMeta {
        routstr_request_id,
        cashu_refund_token,
    }
}

#[cfg(target_arch = "wasm32")]
fn extract_wasm_response_meta(headers: &web_sys::Headers) -> ProviderResponseMeta {
    let routstr_request_id = headers
        .get("x-routstr-request-id")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let cashu_refund_token = headers
        .get("x-cashu")
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    ProviderResponseMeta {
        routstr_request_id,
        cashu_refund_token,
    }
}

async fn send_chat_message_with_meta(
    provider: &AiProviderConfig,
    request: &ChatCompletionRequest,
) -> Result<(ChatCompletionResponse, ProviderResponseMeta), String> {
    if provider.provider_kind == AiProviderKind::Anthropic {
        let resp = send_anthropic_chat_message(provider, request).await?;
        return Ok((resp, ProviderResponseMeta::default()));
    }

    let url = format!("{}/chat/completions", provider.base_url);
    let body = serde_json::to_vec(request)
        .map_err(|e| format!("Failed to serialize chat request: {}", e))?;
    let response = send_provider_request(provider, Method::POST, &url, Some(body)).await?;

    if !response.status().is_success() {
        let status = response.status();
        let body = read_error_body(response).await;
        return Err(format!("Chat request failed ({}): {}", status, body));
    }

    let meta = extract_reqwest_response_meta(response.headers());
    let body = read_bounded_text(response, MAX_CHAT_RESPONSE_BYTES, "chat response").await?;
    let parsed = serde_json::from_str(&body).map_err(|e| {
        format!(
            "Failed to parse chat response: {}. Body preview: {}",
            e,
            preview_body(&body)
        )
    })?;
    Ok((parsed, meta))
}

pub async fn send_chat_message(
    provider: &AiProviderConfig,
    request: &ChatCompletionRequest,
) -> Result<ChatCompletionResponse, String> {
    send_chat_message_with_meta(provider, request)
        .await
        .map(|(resp, _)| resp)
}

/// Send a streaming chat completion request across Web WASM and Native
/// Desktop/Mobile, emitting text/reasoning/tool deltas as they arrive and
/// supporting immediate abort via [`StreamCancelHandle`].
///
/// Automatically attaches `stream_options: { include_usage: true }` for
/// OpenAI-compatible endpoints (falling back cleanly without `stream_options`
/// if an upstream rejects it), and falls back to non-streaming JSON parsing if
/// the upstream server returns `application/json` or rejects `stream: true`.
pub async fn send_chat_message_stream<F>(
    provider: &AiProviderConfig,
    request: &ChatCompletionRequest,
    cancel: &StreamCancelHandle,
    mut on_delta: F,
) -> Result<StreamedChatCompletion, String>
where
    F: FnMut(StreamDelta),
{
    validate_provider_base_url(&provider.base_url)?;

    let is_anthropic = provider.provider_kind == AiProviderKind::Anthropic;
    let headers = build_provider_headers(provider, true)?;

    let build_stream_payload = |include_stream_options: bool| -> Result<(String, Vec<u8>), String> {
        let mut streaming_req = request.clone();
        streaming_req.stream = Some(true);
        streaming_req.stream_options = if !is_anthropic && include_stream_options {
            Some(StreamOptions {
                include_usage: true,
            })
        } else {
            None
        };
        if is_anthropic {
            let anthropic_req = convert_to_anthropic_request(&streaming_req);
            let bytes = serde_json::to_vec(&anthropic_req)
                .map_err(|e| format!("Failed to serialize Anthropic streaming request: {e}"))?;
            Ok((format!("{}/messages", provider.base_url), bytes))
        } else {
            let bytes = serde_json::to_vec(&streaming_req)
                .map_err(|e| format!("Failed to serialize streaming chat request: {e}"))?;
            Ok((format!("{}/chat/completions", provider.base_url), bytes))
        }
    };

    let (url, body_bytes) = build_stream_payload(true)?;

    #[cfg(not(target_arch = "wasm32"))]
    let mut stream_res =
        stream_native_sse(&url, &headers, body_bytes, is_anthropic, cancel, &mut on_delta).await;

    #[cfg(target_arch = "wasm32")]
    let mut stream_res =
        stream_wasm_sse(&url, &headers, body_bytes, is_anthropic, cancel, &mut on_delta).await;

    if !is_anthropic
        && let Err(ref err) = stream_res
        && err.starts_with("RETRY_WITHOUT_STREAM_OPTIONS:")
    {
        let (retry_url, retry_bytes) = build_stream_payload(false)?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            stream_res = stream_native_sse(
                &retry_url,
                &headers,
                retry_bytes,
                false,
                cancel,
                &mut on_delta,
            )
            .await;
        }
        #[cfg(target_arch = "wasm32")]
        {
            stream_res = stream_wasm_sse(
                &retry_url,
                &headers,
                retry_bytes,
                false,
                cancel,
                &mut on_delta,
            )
            .await;
        }
    }

    match stream_res {
        Ok(res) => Ok(res),
        Err(err) if err.starts_with("FALLBACK_NON_STREAM:") => {
            let mut non_stream = request.clone();
            non_stream.stream = None;
            non_stream.stream_options = None;
            let (resp, response_meta) = send_chat_message_with_meta(provider, &non_stream).await?;
            let reasoning = resp
                .choices
                .first()
                .and_then(|c| c.message.reasoning_content.clone());
            let usage = resp.usage.clone();
            if let Some(ref r) = reasoning
                && !r.is_empty()
            {
                on_delta(StreamDelta::Reasoning(r.clone()));
            }
            if let Some(choice) = resp.choices.first()
                && let Some(content) = &choice.message.content
            {
                match content {
                    AssistantContent::Text(t) if !t.is_empty() => {
                        on_delta(StreamDelta::Text(t.clone()));
                    }
                    AssistantContent::Parts(parts) => {
                        for p in parts {
                            if let AssistantContentPart::Text { text } = p
                                && !text.is_empty()
                            {
                                on_delta(StreamDelta::Text(text.clone()));
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(StreamedChatCompletion {
                response: resp,
                reasoning,
                usage,
                response_meta,
                cancelled: false,
            })
        }
        Err(err) => Err(err),
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn stream_native_sse<F>(
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    is_anthropic: bool,
    cancel: &StreamCancelHandle,
    on_delta: &mut F,
) -> Result<StreamedChatCompletion, String>
where
    F: FnMut(StreamDelta),
{
    use futures::StreamExt;

    let client = streaming_http_client()?;
    let mut req = client.post(url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    req = req.body(body);

    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    cancel.set_canceller(move || {
        let _ = tx.send(());
    });

    let response = tokio::select! {
        res = req.send() => {
            res.map_err(|e| format!("Failed to send streaming request: {}", e.without_url()))?
        }
        _ = &mut rx => {
            return Ok(empty_cancelled_completion());
        }
    };

    if !response.status().is_success() {
        let status = response.status();
        let err_body = read_error_body(response).await;
        let lower = err_body.to_ascii_lowercase();
        if matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY) {
            if lower.contains("stream_options") || lower.contains("include_usage") {
                return Err(format!("RETRY_WITHOUT_STREAM_OPTIONS:{status}"));
            }
            if lower.contains("stream") {
                return Err(format!("FALLBACK_NON_STREAM:{status}"));
            }
        }
        return Err(format!("Chat request failed ({status}): {err_body}"));
    }

    let response_meta = extract_reqwest_response_meta(response.headers());
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();

    if content_type.contains("application/json") && !content_type.contains("event-stream") {
        let raw = read_bounded_text(response, MAX_CHAT_RESPONSE_BYTES, "chat response").await?;
        return parse_non_streaming_fallback_body(&raw, is_anthropic, response_meta, on_delta);
    }

    let mut parser = SseStreamAccumulator::new(is_anthropic);
    let mut byte_stream = response.bytes_stream();
    let mut pending_bytes: Vec<u8> = Vec::new();
    let mut total_bytes: usize = 0;
    let mut cancelled = false;

    loop {
        tokio::select! {
            _ = &mut rx => {
                cancelled = true;
                break;
            }
            next_chunk = byte_stream.next() => {
                match next_chunk {
                    Some(Ok(bytes)) => {
                        total_bytes = total_bytes.saturating_add(bytes.len());
                        if total_bytes > MAX_CHAT_RESPONSE_BYTES {
                            return Err("Streaming response exceeded maximum allowed size".to_string());
                        }
                        pending_bytes.extend_from_slice(&bytes);
                        if pending_bytes.len() > MAX_CHAT_RESPONSE_BYTES {
                            return Err("Streaming response exceeded maximum allowed size".to_string());
                        }
                        if let Some(valid_up_to) = utf8_complete_prefix_len(&pending_bytes) {
                            let text = String::from_utf8_lossy(&pending_bytes[..valid_up_to]).into_owned();
                            pending_bytes.drain(..valid_up_to);
                            parser.push_str(&text, on_delta);
                        }
                    }
                    Some(Err(e)) => {
                        if parser.has_any_output() {
                            break;
                        }
                        return Err(format!("Stream interrupted: {}", e.without_url()));
                    }
                    None => break,
                }
            }
        }
    }

    if !pending_bytes.is_empty() {
        let text = String::from_utf8_lossy(&pending_bytes).into_owned();
        parser.push_str(&text, on_delta);
    }
    parser.finish(on_delta);

    Ok(parser.into_completion_with_meta(cancelled, response_meta))
}

#[cfg(target_arch = "wasm32")]
async fn stream_wasm_sse<F>(
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    is_anthropic: bool,
    cancel: &StreamCancelHandle,
    on_delta: &mut F,
) -> Result<StreamedChatCompletion, String>
where
    F: FnMut(StreamDelta),
{
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let Some(window) = web_sys::window() else {
        return Err("FALLBACK_NON_STREAM:no_window".to_string());
    };
    let Ok(abort_controller) = web_sys::AbortController::new() else {
        return Err("FALLBACK_NON_STREAM:no_abort_controller".to_string());
    };
    let abort_for_handle = abort_controller.clone();
    let aborted_flag = Rc::new(RefCell::new(false));
    let aborted_for_handle = aborted_flag.clone();
    cancel.set_canceller(move || {
        *aborted_for_handle.borrow_mut() = true;
        abort_for_handle.abort();
    });

    let init = web_sys::RequestInit::new();
    init.set_method("POST");
    init.set_mode(web_sys::RequestMode::Cors);
    init.set_redirect(web_sys::RequestRedirect::Error);
    init.set_signal(Some(&abort_controller.signal()));
    let body_str = String::from_utf8(body).map_err(|e| format!("Invalid UTF-8 body: {e}"))?;
    init.set_body(&wasm_bindgen::JsValue::from_str(&body_str));

    let js_headers = web_sys::Headers::new()
        .map_err(|_| "FALLBACK_NON_STREAM:headers_init".to_string())?;
    for (k, v) in headers {
        let _ = js_headers.set(k, v);
    }
    init.set_headers(&js_headers);

    let request = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|e| format!("Failed to construct fetch Request: {e:?}"))?;

    let timeout_ms: u32 = (AI_REQUEST_TIMEOUT_SECS * 1000)
        .min(u32::MAX as u64) as u32;
    let resp_val = match crate::platform::future::with_timeout_ms(
        JsFuture::from(window.fetch_with_request(&request)),
        timeout_ms,
    )
    .await
    {
        Ok(Ok(val)) => val,
        Ok(Err(err)) => {
            if *aborted_flag.borrow() {
                return Ok(empty_cancelled_completion());
            }
            return Err(format!("Failed to send streaming request: {err:?}"));
        }
        Err(_) => {
            abort_controller.abort();
            return Err(format!(
                "Streaming request timed out after {AI_REQUEST_TIMEOUT_SECS}s"
            ));
        }
    };
    let response: web_sys::Response = resp_val
        .dyn_into()
        .map_err(|_| "Unexpected fetch response type".to_string())?;

    if !response.ok() {
        let status = response.status();
        let text = match response.text() {
            Ok(p) => JsFuture::from(p)
                .await
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default(),
            Err(_) => String::new(),
        };
        let lower = text.to_ascii_lowercase();
        if status == 400 || status == 422 {
            if lower.contains("stream_options") || lower.contains("include_usage") {
                return Err(format!("RETRY_WITHOUT_STREAM_OPTIONS:{status}"));
            }
            if lower.contains("stream") {
                return Err(format!("FALLBACK_NON_STREAM:{status}"));
            }
        }
        return Err(format!(
            "Chat request failed ({status}): {}",
            preview_body(&text)
        ));
    }

    let response_meta = extract_wasm_response_meta(&response.headers());
    let content_type = response
        .headers()
        .get("content-type")
        .ok()
        .flatten()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if content_type.contains("application/json") && !content_type.contains("event-stream") {
        let text = match response.text() {
            Ok(p) => match crate::platform::future::with_timeout_ms(JsFuture::from(p), timeout_ms)
                .await
            {
                Ok(Ok(v)) => v.as_string().unwrap_or_default(),
                Ok(Err(e)) => return Err(format!("Failed to read response: {e:?}")),
                Err(_) => {
                    abort_controller.abort();
                    return Err(format!(
                        "Response body timed out after {AI_REQUEST_TIMEOUT_SECS}s"
                    ));
                }
            },
            Err(e) => return Err(format!("Failed to read response: {e:?}")),
        };
        if text.len() > MAX_CHAT_RESPONSE_BYTES {
            return Err("Response exceeded maximum allowed size".to_string());
        }
        return parse_non_streaming_fallback_body(&text, is_anthropic, response_meta, on_delta);
    }

    let Some(body_stream) = response.body() else {
        return Err("FALLBACK_NON_STREAM:no_body_stream".to_string());
    };
    let reader: web_sys::ReadableStreamDefaultReader = body_stream
        .get_reader()
        .dyn_into()
        .map_err(|_| "FALLBACK_NON_STREAM:reader_cast".to_string())?;

    let mut parser = SseStreamAccumulator::new(is_anthropic);
    let mut pending_bytes: Vec<u8> = Vec::new();
    let mut total_bytes: usize = 0;

    loop {
        if *aborted_flag.borrow() {
            let _ = reader.cancel();
            return Ok(parser.into_completion_with_meta(true, response_meta));
        }
        let read_res = match crate::platform::future::with_timeout_ms(
            JsFuture::from(reader.read()),
            timeout_ms,
        )
        .await
        {
            Ok(Ok(v)) => v,
            Ok(Err(err)) => {
                if *aborted_flag.borrow() {
                    return Ok(parser.into_completion_with_meta(true, response_meta));
                }
                if parser.has_any_output() {
                    break;
                }
                return Err(format!("Stream interrupted: {err:?}"));
            }
            Err(_) => {
                abort_controller.abort();
                let _ = reader.cancel();
                if parser.has_any_output() {
                    break;
                }
                return Err(format!(
                    "Streaming response timed out after {AI_REQUEST_TIMEOUT_SECS}s"
                ));
            }
        };
        let done = js_sys::Reflect::get(&read_res, &wasm_bindgen::JsValue::from_str("done"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        if done {
            break;
        }
        if let Ok(val) = js_sys::Reflect::get(&read_res, &wasm_bindgen::JsValue::from_str("value"))
            && let Ok(arr) = val.dyn_into::<js_sys::Uint8Array>()
        {
            let chunk = arr.to_vec();
            total_bytes = total_bytes.saturating_add(chunk.len());
            if total_bytes > MAX_CHAT_RESPONSE_BYTES {
                let _ = reader.cancel();
                return Err("Streaming response exceeded maximum allowed size".to_string());
            }
            pending_bytes.extend_from_slice(&chunk);
            if let Some(valid_up_to) = utf8_complete_prefix_len(&pending_bytes) {
                let text = String::from_utf8_lossy(&pending_bytes[..valid_up_to]).into_owned();
                pending_bytes.drain(..valid_up_to);
                parser.push_str(&text, on_delta);
            }
        }
    }

    if !pending_bytes.is_empty() {
        let text = String::from_utf8_lossy(&pending_bytes).into_owned();
        parser.push_str(&text, on_delta);
    }
    parser.finish(on_delta);
    Ok(parser.into_completion_with_meta(*aborted_flag.borrow(), response_meta))
}

fn empty_cancelled_completion() -> StreamedChatCompletion {
    StreamedChatCompletion {
        response: ChatCompletionResponse {
            choices: vec![ChatCompletionChoice {
                message: AssistantMessage {
                    content: Some(AssistantContent::Text(String::new())),
                    reasoning_content: None,
                    tool_calls: Vec::new(),
                },
            }],
            usage: None,
        },
        reasoning: None,
        usage: None,
        response_meta: ProviderResponseMeta::default(),
        cancelled: true,
    }
}

fn parse_non_streaming_fallback_body<F>(
    body: &str,
    is_anthropic: bool,
    response_meta: ProviderResponseMeta,
    on_delta: &mut F,
) -> Result<StreamedChatCompletion, String>
where
    F: FnMut(StreamDelta),
{
    let response = if is_anthropic {
        let parsed: AnthropicMessagesResponse = serde_json::from_str(body)
            .map_err(|e| format!("Failed to parse Anthropic response: {e}"))?;
        parse_anthropic_response(parsed)
    } else {
        serde_json::from_str::<ChatCompletionResponse>(body)
            .map_err(|e| format!("Failed to parse chat response: {e}"))?
    };
    let reasoning = response
        .choices
        .first()
        .and_then(|c| c.message.reasoning_content.clone());
    let usage = response.usage.clone();
    if let Some(ref r) = reasoning
        && !r.is_empty()
    {
        on_delta(StreamDelta::Reasoning(r.clone()));
    }
    if let Some(choice) = response.choices.first()
        && let Some(content) = &choice.message.content
    {
        match content {
            AssistantContent::Text(t) if !t.is_empty() => on_delta(StreamDelta::Text(t.clone())),
            AssistantContent::Parts(parts) => {
                for p in parts {
                    if let AssistantContentPart::Text { text } = p
                        && !text.is_empty()
                    {
                        on_delta(StreamDelta::Text(text.clone()));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(StreamedChatCompletion {
        response,
        reasoning,
        usage,
        response_meta,
        cancelled: false,
    })
}

fn utf8_complete_prefix_len(bytes: &[u8]) -> Option<usize> {
    if bytes.is_empty() {
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(_) => Some(bytes.len()),
        Err(e) => {
            if e.error_len().is_none() {
                // Incomplete multi-byte sequence at the tail: wait for next chunk.
                (e.valid_up_to() > 0).then_some(e.valid_up_to())
            } else {
                // Invalid byte sequence: flush everything with lossy conversion.
                Some(bytes.len())
            }
        }
    }
}

/// Incremental Server-Sent Events parser for both OpenAI-compatible and
/// Anthropic Messages streaming wire formats.
pub(crate) struct SseStreamAccumulator {
    is_anthropic: bool,
    line_buf: String,
    current_event: Option<String>,
    data_lines: Vec<String>,
    text: String,
    reasoning: String,
    tool_calls: std::collections::BTreeMap<usize, ToolCall>,
    openai_usage: Option<TokenUsage>,
    anthropic_input_tokens: Option<u64>,
    anthropic_cache_read_tokens: u64,
    anthropic_cache_creation_tokens: u64,
    anthropic_output_tokens: Option<u64>,
}

impl SseStreamAccumulator {
    pub(crate) fn new(is_anthropic: bool) -> Self {
        Self {
            is_anthropic,
            line_buf: String::new(),
            current_event: None,
            data_lines: Vec::new(),
            text: String::new(),
            reasoning: String::new(),
            tool_calls: std::collections::BTreeMap::new(),
            openai_usage: None,
            anthropic_input_tokens: None,
            anthropic_cache_read_tokens: 0,
            anthropic_cache_creation_tokens: 0,
            anthropic_output_tokens: None,
        }
    }

    pub(crate) fn has_any_output(&self) -> bool {
        !self.text.is_empty() || !self.reasoning.is_empty() || !self.tool_calls.is_empty()
    }

    pub(crate) fn push_str<F>(&mut self, chunk: &str, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        if self.line_buf.len().saturating_add(chunk.len()) > MAX_CHAT_RESPONSE_BYTES {
            self.line_buf.clear();
            self.data_lines.clear();
            return;
        }
        self.line_buf.push_str(chunk);
        while let Some(pos) = self.line_buf.find('\n') {
            let line = self.line_buf[..pos].trim_end_matches('\r').to_string();
            self.line_buf.drain(..=pos);
            self.handle_line(&line, on_delta);
        }
    }

    pub(crate) fn finish<F>(&mut self, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        if !self.line_buf.is_empty() {
            let tail = std::mem::take(&mut self.line_buf);
            let line = tail.trim_end_matches('\r').to_string();
            self.handle_line(&line, on_delta);
        }
        self.flush_event(on_delta);
    }

    fn handle_line<F>(&mut self, line: &str, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        if line.is_empty() {
            self.flush_event(on_delta);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        if let Some(ev) = line.strip_prefix("event:") {
            self.current_event = Some(ev.trim().to_string());
        } else if let Some(data) = line.strip_prefix("data:") {
            let pending_data_bytes: usize = self.data_lines.iter().map(String::len).sum();
            if pending_data_bytes.saturating_add(data.len()) <= MAX_CHAT_RESPONSE_BYTES {
                self.data_lines.push(data.trim_start().to_string());
            }
        }
    }

    fn flush_event<F>(&mut self, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        let event_type = self.current_event.take();
        if self.data_lines.is_empty() {
            return;
        }
        let payload = self.data_lines.join("\n");
        self.data_lines.clear();
        let trimmed = payload.trim();
        if trimmed.is_empty() || trimmed == "[DONE]" {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            return;
        };
        if self.is_anthropic {
            self.apply_anthropic_event(event_type.as_deref(), &value, on_delta);
        } else {
            self.apply_openai_event(&value, on_delta);
        }
    }

    fn apply_openai_event<F>(&mut self, value: &Value, on_delta: &mut F)
    where
        F: FnMut(StreamDelta),
    {
        // OpenAI / OpenRouter / Routstr emit `usage` on the final SSE chunk
        // with `choices: []` when `stream_options.include_usage == true`.
        if let Some(usage_val) = value.get("usage").filter(|v| v.is_object())
            && let Some(parsed_usage) = TokenUsage::from_openai_value(usage_val)
        {
            self.openai_usage = Some(parsed_usage);
        }

        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return;
        };
        let Some(delta) = choice.get("delta") else {
            return;
        };
        if let Some(reasoning) = delta
            .get("reasoning_content")
            .or_else(|| delta.get("reasoning"))
            .and_then(Value::as_str)
            && !reasoning.is_empty()
        {
            self.reasoning.push_str(reasoning);
            on_delta(StreamDelta::Reasoning(reasoning.to_string()));
        }
        if let Some(content) = delta.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            self.text.push_str(content);
            on_delta(StreamDelta::Text(content.to_string()));
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let idx = call.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let entry = self.tool_calls.entry(idx).or_insert_with(|| ToolCall {
                    id: String::new(),
                    call_type: default_function_tool_type(),
                    function: ToolCallFunction {
                        name: String::new(),
                        arguments: String::new(),
                    },
                });
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    entry.id = id.to_string();
                }
                if let Some(func) = call.get("function") {
                    if let Some(name) = func.get("name").and_then(Value::as_str)
                        && !name.is_empty()
                    {
                        let was_empty = entry.function.name.is_empty();
                        entry.function.name.push_str(name);
                        if was_empty {
                            on_delta(StreamDelta::ToolCallStarted(entry.function.name.clone()));
                        }
                    }
                    if let Some(args) = func.get("arguments").and_then(Value::as_str) {
                        entry.function.arguments.push_str(args);
                    }
                }
            }
        }
    }

    fn apply_anthropic_event<F>(
        &mut self,
        event_type: Option<&str>,
        value: &Value,
        on_delta: &mut F,
    ) where
        F: FnMut(StreamDelta),
    {
        let kind = event_type
            .or_else(|| value.get("type").and_then(Value::as_str))
            .unwrap_or("");
        match kind {
            "message_start" => {
                if let Some(usage) = value.get("message").and_then(|m| m.get("usage")) {
                    if let Some(inp) = usage.get("input_tokens").and_then(Value::as_u64) {
                        self.anthropic_input_tokens = Some(inp);
                    }
                    if let Some(cr) = usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                    {
                        self.anthropic_cache_read_tokens = cr;
                    }
                    if let Some(cc) = usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                    {
                        self.anthropic_cache_creation_tokens = cc;
                    }
                    if let Some(out) = usage.get("output_tokens").and_then(Value::as_u64) {
                        self.anthropic_output_tokens = Some(out);
                    }
                }
            }
            "message_delta" => {
                if let Some(usage) = value.get("usage") {
                    if let Some(out) = usage.get("output_tokens").and_then(Value::as_u64) {
                        self.anthropic_output_tokens = Some(out);
                    }
                    if let Some(inp) = usage.get("input_tokens").and_then(Value::as_u64) {
                        self.anthropic_input_tokens = Some(inp);
                    }
                    if let Some(cr) = usage
                        .get("cache_read_input_tokens")
                        .and_then(Value::as_u64)
                    {
                        self.anthropic_cache_read_tokens = cr;
                    }
                    if let Some(cc) = usage
                        .get("cache_creation_input_tokens")
                        .and_then(Value::as_u64)
                    {
                        self.anthropic_cache_creation_tokens = cc;
                    }
                }
            }
            "content_block_start" => {
                let idx = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                if let Some(block) = value.get("content_block")
                    && block.get("type").and_then(Value::as_str) == Some("tool_use")
                {
                    let id = block
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !name.is_empty() {
                        on_delta(StreamDelta::ToolCallStarted(name.clone()));
                    }
                    self.tool_calls.insert(
                        idx,
                        ToolCall {
                            id,
                            call_type: default_function_tool_type(),
                            function: ToolCallFunction {
                                name,
                                arguments: String::new(),
                            },
                        },
                    );
                }
            }
            "content_block_delta" => {
                let idx = value.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
                let Some(delta) = value.get("delta") else {
                    return;
                };
                match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                    "text_delta" => {
                        if let Some(t) = delta.get("text").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            self.text.push_str(t);
                            on_delta(StreamDelta::Text(t.to_string()));
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = delta.get("thinking").and_then(Value::as_str)
                            && !t.is_empty()
                        {
                            self.reasoning.push_str(t);
                            on_delta(StreamDelta::Reasoning(t.to_string()));
                        }
                    }
                    "input_json_delta" => {
                        if let Some(partial) = delta.get("partial_json").and_then(Value::as_str)
                            && let Some(tc) = self.tool_calls.get_mut(&idx)
                        {
                            tc.function.arguments.push_str(partial);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    #[cfg(test)]
    pub(crate) fn into_completion(self, cancelled: bool) -> StreamedChatCompletion {
        self.into_completion_with_meta(cancelled, ProviderResponseMeta::default())
    }

    pub(crate) fn into_completion_with_meta(
        self,
        cancelled: bool,
        response_meta: ProviderResponseMeta,
    ) -> StreamedChatCompletion {
        let tool_calls: Vec<ToolCall> = self
            .tool_calls
            .into_values()
            .filter(|tc| !tc.function.name.is_empty())
            .collect();
        let reasoning = (!self.reasoning.is_empty()).then_some(self.reasoning);
        let content = if self.text.is_empty() && tool_calls.is_empty() {
            None
        } else {
            Some(AssistantContent::Text(self.text))
        };
        let usage = if self.is_anthropic {
            if self.anthropic_input_tokens.is_some()
                || self.anthropic_output_tokens.is_some()
                || self.anthropic_cache_read_tokens > 0
                || self.anthropic_cache_creation_tokens > 0
            {
                Some(TokenUsage::from_anthropic_parts(
                    self.anthropic_input_tokens.unwrap_or(0),
                    self.anthropic_cache_read_tokens,
                    self.anthropic_cache_creation_tokens,
                    self.anthropic_output_tokens.unwrap_or(0),
                ))
            } else {
                None
            }
        } else {
            self.openai_usage
        };
        StreamedChatCompletion {
            response: ChatCompletionResponse {
                choices: vec![ChatCompletionChoice {
                    message: AssistantMessage {
                        content,
                        reasoning_content: reasoning.clone(),
                        tool_calls,
                    },
                }],
                usage: usage.clone(),
            },
            reasoning,
            usage,
            response_meta,
            cancelled,
        }
    }
}

async fn send_anthropic_chat_message(
    provider: &AiProviderConfig,
    request: &ChatCompletionRequest,
) -> Result<ChatCompletionResponse, String> {
    let anthropic_req = convert_to_anthropic_request(request);
    let url = format!("{}/messages", provider.base_url);
    let body = serde_json::to_vec(&anthropic_req)
        .map_err(|e| format!("Failed to serialize Anthropic request: {}", e))?;
    let response = send_provider_request(provider, Method::POST, &url, Some(body)).await?;

    if !response.status().is_success() {
        let status = response.status();
        let body = read_error_body(response).await;
        return Err(format!("Anthropic request failed ({}): {}", status, body));
    }

    let body =
        read_bounded_text(response, MAX_CHAT_RESPONSE_BYTES, "Anthropic response").await?;
    let anthropic_resp: AnthropicMessagesResponse = serde_json::from_str(&body).map_err(|e| {
        format!(
            "Failed to parse Anthropic response: {}. Body preview: {}",
            e,
            preview_body(&body)
        )
    })?;

    Ok(parse_anthropic_response(anthropic_resp))
}

async fn fetch_anthropic_models(
    provider: &AiProviderConfig,
) -> Result<Vec<ChatModel>, String> {
    let url = format!("{}/models", provider.base_url);
    let response = send_provider_request(provider, Method::GET, &url, None).await?;

    if !response.status().is_success() {
        let status = response.status();
        let body = read_error_body(response).await;
        return Err(format!(
            "Failed to fetch Anthropic models ({}): {}",
            status, body
        ));
    }

    let body = read_bounded_text(
        response,
        MAX_MODELS_RESPONSE_BYTES,
        "Anthropic models response",
    )
    .await?;
    let parsed: AnthropicModelsResponse = serde_json::from_str(&body).map_err(|e| {
        format!(
            "Failed to parse Anthropic models response: {}. Body preview: {}",
            e,
            preview_body(&body)
        )
    })?;

    Ok(parsed
        .data
        .into_iter()
        .map(|model| {
            let supports_reasoning = model_id_looks_reasoning(&model.id);
            let max_completion_tokens = Some(anthropic_max_tokens_for_model(&model.id));
            ChatModel {
                name: if model.display_name.trim().is_empty() {
                    model.id.clone()
                } else {
                    model.display_name
                },
                id: model.id,
                description: String::new(),
                kind: ChatModelKind::Chat,
                supports_image_input: model
                    .capabilities
                    .as_ref()
                    .and_then(|c| c.image_input.as_ref())
                    .map(|s| s.supported)
                    .unwrap_or(false),
                supports_reasoning,
                context_length: Some(200_000),
                max_completion_tokens,
                total_cost: None,
                prompt_cost_per_million: None,
                completion_cost_per_million: None,
                pricing_unit: ModelPricingUnit::Unknown,
            }
        })
        .collect())
}

async fn fetch_models_from_endpoint(
    provider: &AiProviderConfig,
    endpoint: &str,
) -> Result<Vec<ChatModel>, String> {
    let url = format!("{}/{}", provider.base_url, endpoint);
    let response = send_provider_request(provider, Method::GET, &url, None).await?;
    if !response.status().is_success() {
        let status = response.status();
        let body = read_error_body(response).await;
        let prefix = if status == StatusCode::NOT_FOUND {
            "404"
        } else {
            "request_failed"
        };
        return Err(format!(
            "{}:Failed to fetch {} ({}): {}",
            prefix, endpoint, status, body
        ));
    }

    let body =
        read_bounded_text(response, MAX_MODELS_RESPONSE_BYTES, "models response").await?;
    let mut parsed: ModelsResponse = serde_json::from_str(&body).map_err(|e| {
        format!(
            "Failed to parse models response: {}. Body preview: {}",
            e,
            preview_body(&body)
        )
    })?;

    parsed
        .data
        .retain(|model| is_supported_model(provider, endpoint, model));

    Ok(parsed
        .data
        .into_iter()
        .map(|model| {
            let kind = model_kind(provider, endpoint, &model).unwrap_or(ChatModelKind::Chat);
            let supports_image_input = model_supports_image_input(&model);
            let supports_reasoning = model_supports_reasoning(&model);
            let context_length = model
                .top_provider
                .as_ref()
                .and_then(|tp| tp.context_length)
                .or(model.context_length)
                .or(model.context_window);
            let max_completion_tokens = model
                .top_provider
                .as_ref()
                .and_then(|tp| tp.max_completion_tokens)
                .or(model.max_completion_tokens);
            let pricing = parse_model_pricing(model.pricing.as_ref(), model.sats_pricing.as_ref());
            ChatModel {
                name: if model.name.trim().is_empty() {
                    model.id.clone()
                } else {
                    model.name
                },
                id: model.id,
                description: model.description,
                kind,
                supports_image_input,
                supports_reasoning,
                context_length,
                max_completion_tokens,
                total_cost: pricing.total_cost,
                prompt_cost_per_million: pricing.prompt_per_million,
                completion_cost_per_million: pricing.completion_per_million,
                pricing_unit: pricing.unit,
            }
        })
        .collect())
}

fn sort_and_dedup_models(models: &mut Vec<ChatModel>) {
    fn dedup_key(model: &ChatModel) -> String {
        let kind = match model.kind {
            ChatModelKind::Chat => "chat",
            ChatModelKind::Image => "image",
        };
        format!("{}:{kind}", model.id)
    }

    let mut deduped = std::collections::BTreeMap::<String, ChatModel>::new();
    for model in models.drain(..) {
        let key = dedup_key(&model);
        match deduped.get_mut(&key) {
            Some(existing) => {
                if existing.description.is_empty() && !model.description.is_empty() {
                    existing.description = model.description.clone();
                }
                if existing.total_cost.is_none() {
                    existing.total_cost = model.total_cost;
                    existing.prompt_cost_per_million = model.prompt_cost_per_million;
                    existing.completion_cost_per_million = model.completion_cost_per_million;
                    existing.pricing_unit = model.pricing_unit;
                }
                if existing.context_length.is_none() {
                    existing.context_length = model.context_length;
                }
                if existing.max_completion_tokens.is_none() {
                    existing.max_completion_tokens = model.max_completion_tokens;
                }
                if !existing.supports_image_input && model.supports_image_input {
                    existing.supports_image_input = true;
                }
                if !existing.supports_reasoning && model.supports_reasoning {
                    existing.supports_reasoning = true;
                }
                if existing.name == existing.id && model.name != model.id {
                    existing.name = model.name.clone();
                }
            }
            None => {
                deduped.insert(key, model);
            }
        }
    }
    models.extend(deduped.into_values());
    models.sort_compact_by(|a, b| {
        model_kind_rank(a.kind)
            .cmp(&model_kind_rank(b.kind))
            .then_with(|| match (a.total_cost, b.total_cost) {
                (Some(a_cost), Some(b_cost)) => a_cost
                    .partial_cmp(&b_cost)
                    .unwrap_or(std::cmp::Ordering::Equal),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.name.cmp(&b.name),
            })
            .then_with(|| a.id.cmp(&b.id))
    });
}

fn is_supported_model(provider: &AiProviderConfig, endpoint: &str, model: &WireModel) -> bool {
    match provider.provider_kind {
        AiProviderKind::Ppq | AiProviderKind::OpenAiCompatible | AiProviderKind::Anthropic => {
            model_kind(provider, endpoint, model).is_some()
        }
    }
}

fn model_kind(
    provider: &AiProviderConfig,
    endpoint: &str,
    model: &WireModel,
) -> Option<ChatModelKind> {
    if provider.provider_kind == AiProviderKind::Anthropic {
        return Some(ChatModelKind::Chat);
    }

    if provider.provider_kind == AiProviderKind::Ppq {
        if endpoint.starts_with("models?type=image") {
            return Some(ChatModelKind::Image);
        }
        if endpoint.starts_with("models?type=video") {
            return None;
        }
        if endpoint == "models" || endpoint.starts_with("models?type=chat") {
            return Some(ChatModelKind::Chat);
        }
    }

    let model_type = model.model_type.trim().to_ascii_lowercase();
    if model_type.is_empty() {
        return Some(ChatModelKind::Chat);
    }
    if model_type == "image" || model_type == "images" || model_type == "image_generation" {
        return Some(ChatModelKind::Image);
    }
    if model_type == "video" || model_type == "videos" || model_type == "video_generation" {
        return None;
    }
    if matches!(
        model_type.as_str(),
        "chat" | "text" | "llm" | "language" | "completion" | "completions"
    ) {
        return Some(ChatModelKind::Chat);
    }

    None
}

fn model_supports_image_input(model: &WireModel) -> bool {
    if model.image_input == Some(true) {
        return true;
    }

    let arch_inputs = model
        .architecture
        .as_ref()
        .and_then(|arch| arch.input_modalities.as_ref());

    if model
        .capabilities
        .iter()
        .flatten()
        .chain(model.input_modalities.iter().flatten())
        .chain(arch_inputs.into_iter().flatten())
        .map(|value| value.trim().to_ascii_lowercase())
        .any(|value| {
            matches!(
                value.as_str(),
                "image" | "images" | "image_input" | "vision"
            )
        })
    {
        return true;
    }

    if let Some(modality) = model
        .architecture
        .as_ref()
        .and_then(|arch| arch.modality.as_deref())
    {
        let input_side = modality.split("->").next().unwrap_or(modality);
        return input_side
            .split(['+', ',', ' ', '/'])
            .map(|token| token.trim().to_ascii_lowercase())
            .any(|token| matches!(token.as_str(), "image" | "images" | "vision"));
    }

    false
}

fn model_id_looks_reasoning(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    lower.contains("reason")
        || lower.contains("thinking")
        || lower.contains("deepseek-r1")
        || lower.contains("/r1")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
        || lower.contains("/o1")
        || lower.contains("/o3")
        || lower.contains("/o4")
        || lower.contains("claude-3-7")
        || lower.contains("claude-sonnet-4")
        || lower.contains("claude-opus-4")
        || lower.contains("qwq")
}

fn model_supports_reasoning(model: &WireModel) -> bool {
    let explicit = model
        .capabilities
        .iter()
        .flatten()
        .chain(model.supported_parameters.iter().flatten())
        .map(|v| v.trim().to_ascii_lowercase())
        .any(|v| {
            matches!(
                v.as_str(),
                "reasoning" | "thinking" | "include_reasoning" | "reasoning_effort"
            )
        });
    explicit || model_id_looks_reasoning(&model.id)
}

fn model_kind_rank(kind: ChatModelKind) -> u8 {
    match kind {
        ChatModelKind::Chat => 0,
        ChatModelKind::Image => 1,
    }
}

pub async fn generate_images(
    provider: &AiProviderConfig,
    request: &ImageGenerationRequest,
) -> Result<ImageGenerationResponse, String> {
    let endpoint = if request.image_url.is_none() {
        "images/generations"
    } else {
        "images/edits"
    };
    let url = format!("{}/{}", provider.base_url, endpoint);
    let body = serde_json::to_vec(request)
        .map_err(|e| format!("Failed to serialize image request: {}", e))?;
    let response = send_provider_request(provider, Method::POST, &url, Some(body)).await?;
    parse_image_generation_response(response).await
}

async fn parse_image_generation_response(
    response: Response,
) -> Result<ImageGenerationResponse, String> {
    if !response.status().is_success() {
        let status = response.status();
        let body = read_error_body(response).await;
        return Err(format!("Image request failed ({}): {}", status, body));
    }

    let body = read_bounded_text(response, MAX_CHAT_RESPONSE_BYTES, "image response").await?;
    let value: Value = serde_json::from_str(&body)
        .map_err(|e| format!("Failed to parse image response: {}", e))?;
    let data = value
        .get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let images = data
        .into_iter()
        .filter_map(|item| {
            let url = item.get("url").and_then(Value::as_str);
            let image_url = item.get("image_url");
            let image_url_string = image_url.and_then(Value::as_str);
            let nested_image_url = image_url
                .and_then(Value::as_object)
                .and_then(|map| map.get("url"))
                .and_then(Value::as_str);
            let b64_json = item.get("b64_json").and_then(Value::as_str);
            let base64 = item.get("base64").and_then(Value::as_str);

            url.and_then(normalize_generated_image_reference)
                .or_else(|| {
                    image_url_string
                        .or(nested_image_url)
                        .and_then(normalize_generated_image_reference)
                })
                .or_else(|| b64_json.and_then(normalize_generated_image_reference))
                .or_else(|| base64.and_then(normalize_generated_image_reference))
                .map(|url| GeneratedImage { url })
        })
        .collect::<Vec<_>>();

    if images.is_empty() {
        let safe_preview: String = serde_json::to_string(&value)
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        return Err(format!(
            "Image response did not include any images: {}",
            preview_body(&safe_preview)
        ));
    }

    Ok(ImageGenerationResponse { images })
}

const ALLOWED_IMAGE_DATA_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

fn is_allowed_image_data_url(value: &str) -> bool {
    let Some(metadata) = value.strip_prefix("data:") else {
        return false;
    };
    let mime_end = metadata.find([';', ',']).unwrap_or(metadata.len());
    ALLOWED_IMAGE_DATA_MIMES
        .iter()
        .any(|mime| *mime == &metadata[..mime_end])
}

fn normalize_generated_image_reference(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with("https://")
        || trimmed.starts_with("http://")
        || is_allowed_image_data_url(trimmed)
        || trimmed.starts_with("blob:")
    {
        return Some(trimmed.to_string());
    }

    if looks_like_base64(trimmed) {
        return Some(format!("data:image/png;base64,{}", trimmed));
    }

    None
}

fn looks_like_base64(value: &str) -> bool {
    value.len() >= 128
        && value.len().is_multiple_of(4)
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'\n' | b'\r')
        })
}

/// Validate an AI provider base URL at both save time and send time.
///
/// Permits `https://` clearnet hosts, `http://` private/LAN development hosts
/// (e.g. Ollama), and `http://*.onion` hidden services when a native Tor/SOCKS5
/// proxy is active.
pub fn validate_provider_base_url(base_url: &str) -> Result<(), String> {
    let parsed =
        Url::parse(base_url).map_err(|_| "Base URL must be an absolute URL".to_string())?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Base URL must not include embedded credentials".to_string());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("Base URL must not include a query string or fragment".to_string());
    }
    if is_disallowed_provider_host(&parsed) {
        return Err(
            "Base URL must not target link-local, cloud metadata, or unspecified addresses"
                .to_string(),
        );
    }
    let is_onion = parsed
        .host_str()
        .is_some_and(|h| h.strip_suffix('.').unwrap_or(h).to_ascii_lowercase().ends_with(".onion"));
    match parsed.scheme() {
        "https" => Ok(()),
        "http" if is_onion && is_proxy_active() => Ok(()),
        "http" if is_onion => Err("HTTP .onion AI nodes require an active native Tor/SOCKS5 proxy".to_string()),
        "http" if !crate::utils::validation::is_public_host(&parsed) => Ok(()),
        "http" => Err(
            "Base URL must use https unless it targets localhost or a private development host"
                .to_string(),
        ),
        _ => Err("Base URL must be an absolute HTTP/HTTPS URL".to_string()),
    }
}

/// Returns `true` when `base_url` is a valid provider endpoint pointing at
/// localhost or a private/LAN host (e.g. local Ollama), where an API key is
/// optional.
pub fn is_local_or_private_base_url(base_url: &str) -> bool {
    if validate_provider_base_url(base_url).is_err() {
        return false;
    }
    Url::parse(base_url)
        .ok()
        .is_some_and(|parsed| !crate::utils::validation::is_public_host(&parsed))
}

fn is_disallowed_provider_host(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(addr)) => addr.is_link_local() || addr.is_unspecified(),
        Some(url::Host::Ipv6(addr)) => {
            if let Some(v4) = addr.to_ipv4_mapped() {
                v4.is_link_local() || v4.is_unspecified()
            } else {
                addr.is_unspecified() || (addr.segments()[0] & 0xffc0) == 0xfe80
            }
        }
        Some(url::Host::Domain(domain)) => {
            let lower = domain.strip_suffix('.').unwrap_or(domain).to_ascii_lowercase();
            lower == "0.0.0.0"
                || lower.starts_with("169.254.")
                || lower == "metadata.google.internal"
                || lower == "metadata.goog"
        }
        None => true,
    }
}

async fn read_bounded_text(
    response: Response,
    max_bytes: usize,
    context: &str,
) -> Result<String, String> {
    let bytes = read_response_bytes_bounded(response, max_bytes)
        .await
        .map_err(|e| format!("Failed to read {context}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn read_error_body(response: Response) -> String {
    match read_response_bytes_bounded(response, MAX_ERROR_BODY_BYTES).await {
        Ok(bytes) => preview_body(&String::from_utf8_lossy(&bytes)),
        Err(_) => "<response body omitted>".to_string(),
    }
}

async fn send_with_ai_timeout(request: reqwest::RequestBuilder) -> Result<Response, String> {
    #[cfg(not(target_arch = "wasm32"))]
    let result = request
        .timeout(std::time::Duration::from_secs(AI_REQUEST_TIMEOUT_SECS))
        .send()
        .await;

    #[cfg(target_arch = "wasm32")]
    let result = match crate::platform::future::with_timeout_ms(
        request.send(),
        (AI_REQUEST_TIMEOUT_SECS * 1000) as u32,
    )
    .await
    {
        Ok(res) => res,
        Err(_) => {
            return Err(format!(
                "AI provider request timed out after {AI_REQUEST_TIMEOUT_SECS}s"
            ));
        }
    };

    result.map_err(|e| {
        if e.is_timeout() {
            format!("AI provider request timed out after {AI_REQUEST_TIMEOUT_SECS}s")
        } else {
            format!("Failed to send request: {}", e.without_url())
        }
    })
}

fn build_provider_headers(
    provider: &AiProviderConfig,
    has_json_body: bool,
) -> Result<Vec<(String, String)>, String> {
    let mut headers = Vec::new();
    match &provider.auth {
        ProviderAuth::PpqManaged { api_key } => {
            let Some(api_key) = api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
            else {
                return Err("PPQ account is not set up yet".to_string());
            };
            headers.push(("Authorization".to_string(), format!("Bearer {api_key}")));
        }
        ProviderAuth::Routstr { api_key } => {
            let Some(api_key) = api_key
                .as_deref()
                .map(str::trim)
                .filter(|key| !key.is_empty())
            else {
                return Err("Routstr account is not set up yet".to_string());
            };
            headers.push(("Authorization".to_string(), format!("Bearer {api_key}")));
        }
        ProviderAuth::BearerToken(api_key) => {
            let trimmed = api_key.trim();
            if !trimmed.is_empty() {
                headers.push(("Authorization".to_string(), format!("Bearer {trimmed}")));
            }
        }
        ProviderAuth::XApiKey(api_key) => {
            let trimmed = api_key.trim();
            if !trimmed.is_empty() {
                headers.push(("x-api-key".to_string(), trimmed.to_string()));
            }
            headers.push(("anthropic-version".to_string(), "2023-06-01".to_string()));
            headers.push((
                "anthropic-dangerous-direct-browser-access".to_string(),
                "true".to_string(),
            ));
        }
    }
    if has_json_body {
        headers.push(("Content-Type".to_string(), "application/json".to_string()));
    }
    Ok(headers)
}

async fn send_provider_request(
    provider: &AiProviderConfig,
    method: Method,
    url: &str,
    body: Option<Vec<u8>>,
) -> Result<Response, String> {
    validate_provider_base_url(&provider.base_url)?;
    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let headers = build_provider_headers(provider, body.is_some())?;

    let mut request = client.request(method, url);
    for (k, v) in headers {
        request = request.header(k, v);
    }
    if let Some(body_bytes) = body {
        request = request.body(body_bytes);
    }
    send_with_ai_timeout(request).await
}

fn json_f64(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| {
        let v = value.get(*k)?;
        v.as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
    })
}

#[derive(Debug, Default, PartialEq)]
struct ParsedModelPricing {
    total_cost: Option<f64>,
    prompt_per_million: Option<f64>,
    completion_per_million: Option<f64>,
    unit: ModelPricingUnit,
}

/// Unified model pricing parser across OpenRouter strings, PPQ nested
/// `pricing.api.{input_per_1M, output_per_1M}` numbers, and Routstr USD floats
/// or `sats_pricing`.
fn parse_model_pricing(pricing: Option<&Value>, sats_pricing: Option<&Value>) -> ParsedModelPricing {
    if let Some(p) = pricing {
        // 1. PPQ shape: `pricing.api.input_per_1M` / `output_per_1M` or flat `input_per_1M`
        let api_obj = p.get("api").unwrap_or(p);
        if let (Some(inp), Some(out)) = (
            json_f64(api_obj, &["input_per_1M", "input_per_1m", "input_per_million"]),
            json_f64(api_obj, &["output_per_1M", "output_per_1m", "output_per_million"]),
        ) {
            let total = (inp + out) / 1_000_000.0;
            let unit = if inp <= 0.0 && out <= 0.0 {
                ModelPricingUnit::Free
            } else {
                ModelPricingUnit::UsdPerMillion
            };
            return ParsedModelPricing {
                total_cost: Some(total),
                prompt_per_million: Some(inp),
                completion_per_million: Some(out),
                unit,
            };
        }

        // 2. OpenRouter / Routstr `prompt` & `completion` (string OR float, per token)
        if let (Some(prompt), Some(completion)) = (
            json_f64(p, &["prompt", "input"]),
            json_f64(p, &["completion", "output"]),
        ) {
            let total = prompt + completion;
            let p_1m = prompt * 1_000_000.0;
            let c_1m = completion * 1_000_000.0;
            let unit = if total <= 0.0 {
                ModelPricingUnit::Free
            } else {
                ModelPricingUnit::UsdPerMillion
            };
            return ParsedModelPricing {
                total_cost: Some(total),
                prompt_per_million: Some(p_1m),
                completion_per_million: Some(c_1m),
                unit,
            };
        }
    }

    // 3. Routstr `sats_pricing` (`prompt` / `completion` sats per token)
    if let Some(sp) = sats_pricing
        && let (Some(prompt), Some(completion)) = (
            json_f64(sp, &["prompt", "input"]),
            json_f64(sp, &["completion", "output"]),
        )
    {
        let total = prompt + completion;
        let p_1m = prompt * 1_000_000.0;
        let c_1m = completion * 1_000_000.0;
        let unit = if total <= 0.0 {
            ModelPricingUnit::Free
        } else {
            ModelPricingUnit::SatsPerMillion
        };
        return ParsedModelPricing {
            total_cost: Some(total),
            prompt_per_million: Some(p_1m),
            completion_per_million: Some(c_1m),
            unit,
        };
    }

    ParsedModelPricing::default()
}

#[cfg(test)]
fn parse_total_cost(pricing: &Value) -> Option<f64> {
    parse_model_pricing(Some(pricing), None).total_cost
}

fn preview_body(body: &str) -> String {
    body.trim().chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stores::ai_provider_store::{
        ppq_provider, AiProviderConfig, AiProviderKind, ProviderAuth,
    };

    #[test]
    fn parses_total_cost_across_openrouter_ppq_and_routstr_shapes() {
        // OpenRouter string shape
        let openrouter = json!({ "prompt": "0.1", "completion": "0.2" });
        let total = parse_total_cost(&openrouter).unwrap();
        assert!((total - 0.3).abs() < f64::EPSILON);

        // PPQ nested per-1M numeric shape
        let ppq = json!({ "api": { "input_per_1M": 3.0, "output_per_1M": 15.0 } });
        let parsed = parse_model_pricing(Some(&ppq), None);
        assert_eq!(parsed.unit, ModelPricingUnit::UsdPerMillion);
        assert_eq!(parsed.prompt_cost_per_million_for_test(), Some(3.0));
        assert_eq!(parsed.completion_cost_per_million_for_test(), Some(15.0));

        // Routstr numeric per-token USD shape
        let routstr_usd = json!({ "prompt": 0.0000015, "completion": 0.000006 });
        let parsed_r = parse_model_pricing(Some(&routstr_usd), None);
        assert_eq!(parsed_r.unit, ModelPricingUnit::UsdPerMillion);
        assert!((parsed_r.prompt_per_million.unwrap() - 1.5).abs() < 1e-6);

        // Routstr sats_pricing fallback
        let routstr_sats = json!({ "prompt": 0.000002, "completion": 0.000008 });
        let parsed_s = parse_model_pricing(None, Some(&routstr_sats));
        assert_eq!(parsed_s.unit, ModelPricingUnit::SatsPerMillion);
        assert!((parsed_s.prompt_per_million.unwrap() - 2.0).abs() < 1e-6);
    }

    impl ParsedModelPricing {
        fn prompt_cost_per_million_for_test(&self) -> Option<f64> {
            self.prompt_per_million
        }
        fn completion_cost_per_million_for_test(&self) -> Option<f64> {
            self.completion_per_million
        }
    }

    #[test]
    fn ignores_non_chat_pricing_shapes() {
        let value = json!({ "low_1024": "0.01" });
        assert_eq!(parse_total_cost(&value), None);
    }

    #[test]
    fn anthropic_adapter_fixes_all_four_bugs() {
        let request = ChatCompletionRequest::new(
            "claude-3-haiku-20240307".to_string(),
            vec![
                ChatMessage {
                    role: ChatRole::System,
                    content: ChatMessageContent::Text("System A.".to_string()),
                    tool_call_id: None,
                    tool_calls: None,
                },
                ChatMessage {
                    role: ChatRole::System,
                    content: ChatMessageContent::Text("System B.".to_string()),
                    tool_call_id: None,
                    tool_calls: None,
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: ChatMessageContent::Text("First user msg".to_string()),
                    tool_call_id: None,
                    tool_calls: None,
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: ChatMessageContent::Parts(vec![
                        ChatMessagePart::Text {
                            text: "Second user msg".to_string(),
                        },
                        ChatMessagePart::ImageUrl {
                            image_url: ChatImageUrl {
                                url: "data:image/png;base64,iVBORw0KGgo=".to_string(),
                            },
                        },
                    ]),
                    tool_call_id: None,
                    tool_calls: None,
                },
            ],
            None,
        );

        let converted = convert_to_anthropic_request(&request);
        // 1. Concatenated system prompts
        assert_eq!(converted.system.as_deref(), Some("System A.\n\nSystem B."));
        // 2. Model-aware max_tokens for Claude 3.0
        assert_eq!(converted.max_tokens, 4096);
        // 3. Consecutive User messages merged into a single User turn
        assert_eq!(converted.messages.len(), 1);
        match &converted.messages[0] {
            AnthropicMessage::User {
                content: Value::Array(blocks),
            } => {
                assert_eq!(blocks.len(), 3);
                // 4. Base64 data URL converted into Anthropic base64 source
                assert_eq!(blocks[2]["source"]["type"], "base64");
                assert_eq!(blocks[2]["source"]["media_type"], "image/png");
                assert_eq!(blocks[2]["source"]["data"], "iVBORw0KGgo=");
            }
            other => panic!("expected merged user array blocks, got {other:?}"),
        }
    }

    #[test]
    fn openai_sse_parser_handles_reasoning_text_and_tool_calls() {
        let mut acc = SseStreamAccumulator::new(false);
        let mut deltas = Vec::new();
        let stream = concat!(
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"Let me think...\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"world!\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"get_profile\",\"arguments\":\"{\\\"pub\"}}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"key\\\":\\\"abc\\\"}\"}}]}}]}\n\n",
            "data: [DONE]\n\n"
        );
        acc.push_str(stream, &mut |d| deltas.push(d));
        acc.finish(&mut |d| deltas.push(d));

        let completed = acc.into_completion(false);
        assert_eq!(completed.reasoning.as_deref(), Some("Let me think..."));
        let msg = &completed.response.choices[0].message;
        assert_eq!(
            msg.content,
            Some(AssistantContent::Text("Hello world!".to_string()))
        );
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "call_1");
        assert_eq!(msg.tool_calls[0].function.name, "get_profile");
        assert_eq!(msg.tool_calls[0].function.arguments, "{\"pubkey\":\"abc\"}");
        assert!(deltas.contains(&StreamDelta::Reasoning("Let me think...".to_string())));
        assert!(deltas.contains(&StreamDelta::ToolCallStarted("get_profile".to_string())));
    }

    #[test]
    fn anthropic_sse_parser_handles_thinking_text_and_tool_use() {
        let mut acc = SseStreamAccumulator::new(true);
        let mut deltas = Vec::new();
        let stream = concat!(
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"Step 1\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"Answer\"}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":2,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_9\",\"name\":\"search_notes\",\"input\":{}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":2,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"q\\\":\\\"nostr\\\"}\"}}\n\n"
        );
        acc.push_str(stream, &mut |d| deltas.push(d));
        acc.finish(&mut |d| deltas.push(d));

        let completed = acc.into_completion(false);
        assert_eq!(completed.reasoning.as_deref(), Some("Step 1"));
        let msg = &completed.response.choices[0].message;
        assert_eq!(msg.content, Some(AssistantContent::Text("Answer".to_string())));
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].id, "toolu_9");
        assert_eq!(msg.tool_calls[0].function.name, "search_notes");
        assert_eq!(msg.tool_calls[0].function.arguments, "{\"q\":\"nostr\"}");
    }

    #[test]
    fn merge_default_model_preserves_discovered_models() {
        let mut list = vec![default_model_entry("model-b")];
        merge_default_model(&mut list, Some("model-a"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "model-a");
        assert_eq!(list[1].id, "model-b");
    }

    #[test]
    fn preview_body_is_utf8_safe_for_multibyte_text() {
        let body = format!("  {}  ", "🙂".repeat(250));
        let preview = preview_body(&body);
        assert_eq!(preview.chars().count(), 200);
        assert!(preview.chars().all(|ch| ch == '🙂'));
    }

    #[test]
    fn sort_and_dedup_models_keeps_distinct_kinds_for_same_id() {
        let mut models = vec![
            ChatModel {
                id: "google/gemini-2.5-flash".to_string(),
                name: "Gemini Chat".to_string(),
                description: String::new(),
                kind: ChatModelKind::Chat,
                supports_image_input: false,
                supports_reasoning: false,
                context_length: None,
                max_completion_tokens: None,
                total_cost: None,
                prompt_cost_per_million: None,
                completion_cost_per_million: None,
                pricing_unit: ModelPricingUnit::Unknown,
            },
            ChatModel {
                id: "google/gemini-2.5-flash".to_string(),
                name: "Gemini Image".to_string(),
                description: "image".to_string(),
                kind: ChatModelKind::Image,
                supports_image_input: false,
                supports_reasoning: false,
                context_length: None,
                max_completion_tokens: None,
                total_cost: None,
                prompt_cost_per_million: None,
                completion_cost_per_million: None,
                pricing_unit: ModelPricingUnit::Unknown,
            },
        ];

        sort_and_dedup_models(&mut models);

        assert_eq!(models.len(), 2);
        assert!(models.iter().any(|model| model.kind == ChatModelKind::Chat));
        assert!(models
            .iter()
            .any(|model| model.kind == ChatModelKind::Image));
    }

    #[test]
    fn keeps_chat_and_image_models_for_ppq() {
        let provider = ppq_provider(None);
        assert!(is_supported_model(
            &provider,
            "models",
            &WireModel {
                id: "claude".to_string(),
                name: "Claude".to_string(),
                description: String::new(),
                model_type: "chat".to_string(),
                image_input: None,
                capabilities: None,
                input_modalities: None,
                architecture: None,
                supported_parameters: None,
                context_length: None,
                context_window: None,
                max_completion_tokens: None,
                top_provider: None,
                pricing: None,
                sats_pricing: None,
            }
        ));
        assert!(is_supported_model(
            &provider,
            "models?type=image",
            &WireModel {
                id: "image".to_string(),
                name: "Image".to_string(),
                description: String::new(),
                model_type: String::new(),
                image_input: None,
                capabilities: None,
                input_modalities: None,
                architecture: None,
                supported_parameters: None,
                context_length: None,
                context_window: None,
                max_completion_tokens: None,
                top_provider: None,
                pricing: None,
                sats_pricing: None,
            }
        ));
    }

    #[test]
    fn image_data_urls_are_limited_to_raster_mimes() {
        assert!(is_allowed_image_data_url("data:image/png;base64,iVBORw0KGgo="));
        assert!(is_allowed_image_data_url("data:image/jpeg;base64,/9j/4AAQ"));
        assert!(is_allowed_image_data_url("data:image/webp;base64,UklGRg=="));
        assert!(is_allowed_image_data_url("data:image/gif;base64,R0lGODlh"));
        assert!(!is_allowed_image_data_url("data:image/svg+xml;base64,PHN2Zz4="));
        assert!(!is_allowed_image_data_url("data:text/html;base64,PHNjcmlwdD4="));
    }

    #[test]
    fn converts_openai_request_to_anthropic_format() {
        let request = ChatCompletionRequest::new(
            "claude-sonnet-4-20250514".to_string(),
            vec![
                ChatMessage {
                    role: ChatRole::System,
                    content: ChatMessageContent::Text("You are helpful.".to_string()),
                    tool_call_id: None,
                    tool_calls: None,
                },
                ChatMessage {
                    role: ChatRole::User,
                    content: ChatMessageContent::Text("Hello".to_string()),
                    tool_call_id: None,
                    tool_calls: None,
                },
            ],
            None,
        );

        let anthropic_req = convert_to_anthropic_request(&request);
        assert_eq!(anthropic_req.system, Some("You are helpful.".to_string()));
        assert_eq!(anthropic_req.max_tokens, 8192);
        assert_eq!(anthropic_req.messages.len(), 1);
    }

    #[test]
    fn anthropic_request_coalesces_consecutive_tool_results_into_single_user_turn() {
        let request = ChatCompletionRequest::new(
            "claude-sonnet-4-20250514".to_string(),
            vec![
                ChatMessage {
                    role: ChatRole::User,
                    content: ChatMessageContent::Text("Check two things".to_string()),
                    tool_call_id: None,
                    tool_calls: None,
                },
                ChatMessage {
                    role: ChatRole::Assistant,
                    content: ChatMessageContent::Text(String::new()),
                    tool_call_id: None,
                    tool_calls: Some(vec![
                        ToolCall {
                            id: "toolu_1".to_string(),
                            call_type: "function".to_string(),
                            function: ToolCallFunction {
                                name: "a".to_string(),
                                arguments: "{}".to_string(),
                            },
                        },
                        ToolCall {
                            id: "toolu_2".to_string(),
                            call_type: "function".to_string(),
                            function: ToolCallFunction {
                                name: "b".to_string(),
                                arguments: "{}".to_string(),
                            },
                        },
                    ]),
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: ChatMessageContent::Text("res1".to_string()),
                    tool_call_id: Some("toolu_1".to_string()),
                    tool_calls: None,
                },
                ChatMessage {
                    role: ChatRole::Tool,
                    content: ChatMessageContent::Text("res2".to_string()),
                    tool_call_id: Some("toolu_2".to_string()),
                    tool_calls: None,
                },
            ],
            None,
        );

        let anthropic_req = convert_to_anthropic_request(&request);
        assert_eq!(anthropic_req.messages.len(), 3);
        match &anthropic_req.messages[2] {
            AnthropicMessage::User {
                content: Value::Array(blocks),
            } => {
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[0]["tool_use_id"], "toolu_1");
                assert_eq!(blocks[1]["tool_use_id"], "toolu_2");
            }
            other => panic!("expected array of tool_result blocks, got {other:?}"),
        }
    }

    #[test]
    fn ppq_options_populate_plugins_zdr_pii_and_auto_route() {
        let provider = ppq_provider(None);
        let opts = PpqChatOptions {
            web_search: true,
            zdr: true,
            pii_redaction: true,
            auto_route: true,
        };
        let req = ChatCompletionRequest::new("gpt-4o".to_string(), vec![], None)
            .apply_ppq_options(&provider, &opts);
        assert_eq!(req.model, "auto");
        assert_eq!(req.plugins, Some(vec![json!({"id": "web"})]));
        assert_eq!(req.provider, Some(json!({"zdr": true})));
        assert_eq!(req.pii_redaction, Some(true));
    }

    #[test]
    fn resolves_custom_provider_auth_headers_cleanly() {
        let provider = AiProviderConfig {
            id: "custom".to_string(),
            name: "Custom".to_string(),
            base_url: "https://example.com/v1".to_string(),
            provider_kind: AiProviderKind::Anthropic,
            auth: ProviderAuth::XApiKey("secret".to_string()),
            is_builtin: false,
            default_model: Some("claude-sonnet-4-20250514".to_string()),
        };
        let headers = build_provider_headers(&provider, true).unwrap();
        assert!(headers.iter().any(|(k, v)| k == "x-api-key" && v == "secret"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));
        assert!(headers.iter().any(|(k, v)| {
            k == "anthropic-dangerous-direct-browser-access" && v == "true"
        }));
    }

    #[test]
    fn local_private_url_detection_and_empty_key_omits_auth_headers() {
        assert!(is_local_or_private_base_url("http://127.0.0.1:11434/v1"));
        assert!(is_local_or_private_base_url("http://localhost:11434/v1"));
        assert!(is_local_or_private_base_url("http://192.168.1.5:11434/v1"));
        assert!(!is_local_or_private_base_url("https://api.openai.com/v1"));
        assert!(!is_local_or_private_base_url("http://169.254.169.254/v1"));

        let ollama = AiProviderConfig {
            id: "ollama".to_string(),
            name: "Ollama (Local)".to_string(),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            provider_kind: AiProviderKind::OpenAiCompatible,
            auth: ProviderAuth::BearerToken(String::new()),
            is_builtin: false,
            default_model: Some("llama3.2".to_string()),
        };
        let headers = build_provider_headers(&ollama, true).unwrap();
        assert!(!headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("authorization")));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "Content-Type" && v == "application/json"));

        let local_anthropic = AiProviderConfig {
            id: "local-anthropic".to_string(),
            name: "Local Anthropic Proxy".to_string(),
            base_url: "http://127.0.0.1:8000/v1".to_string(),
            provider_kind: AiProviderKind::Anthropic,
            auth: ProviderAuth::XApiKey("   ".to_string()),
            is_builtin: false,
            default_model: None,
        };
        let a_headers = build_provider_headers(&local_anthropic, false).unwrap();
        assert!(!a_headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("x-api-key")));
        assert!(a_headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));
    }

    #[test]
    fn parses_routstr_architecture_input_modalities_for_vision() {
        let payload = r#"{
            "data": [
                {
                    "id": "openai/gpt-4o",
                    "name": "GPT-4o",
                    "architecture": {
                        "modality": "text+image->text",
                        "input_modalities": ["text", "image"],
                        "output_modalities": ["text"]
                    }
                },
                {
                    "id": "anthropic/claude-3.7-sonnet",
                    "architecture": {
                        "modality": "text+image->text"
                    }
                },
                {
                    "id": "meta-llama/llama-3.3-70b",
                    "architecture": {
                        "modality": "text->text",
                        "input_modalities": ["text"],
                        "output_modalities": ["text"]
                    }
                },
                {
                    "id": "black-forest-labs/flux",
                    "architecture": {
                        "modality": "text->image",
                        "input_modalities": ["text"],
                        "output_modalities": ["image"]
                    }
                }
            ]
        }"#;
        let parsed: ModelsResponse = serde_json::from_str(payload).unwrap();
        assert_eq!(parsed.data.len(), 4);
        assert!(model_supports_image_input(&parsed.data[0]));
        assert!(model_supports_image_input(&parsed.data[1]));
        assert!(!model_supports_image_input(&parsed.data[2]));
        assert!(!model_supports_image_input(&parsed.data[3]));
    }

    #[test]
    fn anthropic_direct_browser_access_header_is_only_sent_for_x_api_key() {
        let openai = AiProviderConfig {
            id: "openai".to_string(),
            name: "OpenAI".to_string(),
            base_url: "https://api.openai.com/v1".to_string(),
            provider_kind: AiProviderKind::OpenAiCompatible,
            auth: ProviderAuth::BearerToken("sk-test".to_string()),
            is_builtin: false,
            default_model: None,
        };
        let openai_headers = build_provider_headers(&openai, true).unwrap();
        assert!(!openai_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("anthropic-dangerous-direct-browser-access")));

        let anthropic = AiProviderConfig {
            id: "anthropic".to_string(),
            name: "Anthropic".to_string(),
            base_url: "https://api.anthropic.com/v1".to_string(),
            provider_kind: AiProviderKind::Anthropic,
            auth: ProviderAuth::XApiKey("sk-ant-test".to_string()),
            is_builtin: false,
            default_model: None,
        };
        let anthropic_headers = build_provider_headers(&anthropic, true).unwrap();
        assert!(anthropic_headers.iter().any(|(k, v)| {
            k == "anthropic-dangerous-direct-browser-access" && v == "true"
        }));
    }

    #[test]
    fn normalizes_openai_and_anthropic_usage_across_streaming_and_non_streaming() {
        // 1. OpenAI non-streaming: prompt_tokens (1000) ALREADY includes cached_tokens (600).
        let openai_body = r#"{
            "choices": [{"message": {"content": "Hi"}}],
            "usage": {
                "prompt_tokens": 1000,
                "completion_tokens": 250,
                "total_tokens": 1250,
                "prompt_tokens_details": {"cached_tokens": 600}
            }
        }"#;
        let parsed: ChatCompletionResponse = serde_json::from_str(openai_body).unwrap();
        let u = parsed.usage.expect("openai non-streaming usage");
        assert_eq!(u.prompt_tokens, 1000);
        assert_eq!(u.completion_tokens, 250);
        assert_eq!(u.total_tokens, 1250);
        assert_eq!(u.cached_tokens, Some(600));

        // 2. OpenAI streaming: final empty-choices SSE chunk carries usage.
        let mut openai_acc = SseStreamAccumulator::new(false);
        let mut deltas = Vec::new();
        let openai_sse = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":420,\"completion_tokens\":80,\"total_tokens\":500,\"prompt_cache_hit_tokens\":100}}\n\n",
            "data: [DONE]\n\n"
        );
        openai_acc.push_str(openai_sse, &mut |d| deltas.push(d));
        openai_acc.finish(&mut |d| deltas.push(d));
        let openai_done = openai_acc.into_completion(false);
        let ou = openai_done.usage.expect("openai streaming usage");
        assert_eq!(ou.prompt_tokens, 420);
        assert_eq!(ou.completion_tokens, 80);
        assert_eq!(ou.total_tokens, 500);
        assert_eq!(ou.cached_tokens, Some(100));

        // 3. Anthropic streaming: message_start carries input+cache tokens, message_delta carries output_tokens.
        // Dialect invariant: Anthropic prompt_tokens = input_tokens + cache_read + cache_creation.
        let mut anth_acc = SseStreamAccumulator::new(true);
        let anth_sse = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":200,\"cache_read_input_tokens\":500,\"cache_creation_input_tokens\":100,\"output_tokens\":1}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Done\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":75}}\n\n"
        );
        anth_acc.push_str(anth_sse, &mut |_| {});
        anth_acc.finish(&mut |_| {});
        let anth_done = anth_acc.into_completion(false);
        let au = anth_done.usage.expect("anthropic streaming usage");
        assert_eq!(au.prompt_tokens, 800);
        assert_eq!(au.completion_tokens, 75);
        assert_eq!(au.total_tokens, 875);
        assert_eq!(au.cached_tokens, Some(500));
        assert_eq!(au.cache_creation_tokens, Some(100));

        // 4. Anthropic non-streaming normalization matches streaming invariant.
        let anth_resp: AnthropicMessagesResponse = serde_json::from_str(
            r#"{
                "content": [{"type": "text", "text": "OK"}],
                "usage": {
                    "input_tokens": 300,
                    "cache_read_input_tokens": 400,
                    "cache_creation_input_tokens": 50,
                    "output_tokens": 90
                }
            }"#,
        )
        .unwrap();
        let converted = parse_anthropic_response(anth_resp);
        let cu = converted.usage.expect("anthropic non-streaming usage");
        assert_eq!(cu.prompt_tokens, 750);
        assert_eq!(cu.completion_tokens, 90);
        assert_eq!(cu.total_tokens, 840);
        assert_eq!(cu.cached_tokens, Some(400));
        assert_eq!(cu.cache_creation_tokens, Some(50));
    }

    #[test]
    fn chat_model_effective_budget_uses_top_provider_and_redacts_cashu_meta() {
        let m = ChatModel {
            id: "test/model".to_string(),
            name: "Test".to_string(),
            description: String::new(),
            kind: ChatModelKind::Chat,
            supports_image_input: false,
            supports_reasoning: false,
            context_length: Some(32_000),
            max_completion_tokens: Some(8_000),
            total_cost: None,
            prompt_cost_per_million: None,
            completion_cost_per_million: None,
            pricing_unit: ModelPricingUnit::Unknown,
        };
        assert_eq!(m.effective_input_token_budget(), 24_000);

        let meta = ProviderResponseMeta {
            routstr_request_id: Some("req-123".to_string()),
            cashu_refund_token: Some("cashuAsecretrefundtoken".to_string()),
        };
        let dbg = format!("{meta:?}");
        assert!(dbg.contains("req-123"));
        assert!(!dbg.contains("cashuAsecretrefundtoken"));
        assert!(dbg.contains("[REDACTED]"));

        // Verify stream_options serialization omits when None and emits include_usage when Some.
        let mut req = ChatCompletionRequest::new("gpt-4o".to_string(), vec![], None);
        let without = serde_json::to_string(&req).unwrap();
        assert!(!without.contains("stream_options"));
        req.stream = Some(true);
        req.stream_options = Some(StreamOptions {
            include_usage: true,
        });
        let with = serde_json::to_string(&req).unwrap();
        assert!(with.contains(r#""stream_options":{"include_usage":true}"#));
    }
}
