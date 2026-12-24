//! Asking the user for a file, on every platform.

#[cfg(all(feature = "native", not(feature = "mobile_platform")))]
use crate::utils::media::mime_type_from_filename;
use dioxus::prelude::*;
use std::cell::Cell;

/// A file the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickedFile {
    pub name: String,
    pub bytes: Vec<u8>,
    pub mime_type: String,
}

/// The answer to a pick: the file, or why there is none.
pub type FilePicked = Result<PickedFile, String>;

/// What a picker accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileSpec {
    /// A file input's `accept`: MIME types (`image/*`), extensions (`.gif`), or both.
    pub accept: &'static str,
    /// The largest file taken, in bytes.
    pub max_bytes: usize,
}

impl FileSpec {
    /// The message for a file outside the spec.
    fn refusal(&self, file: &PickedFile) -> Option<String> {
        if file.bytes.len() > self.max_bytes {
            return Some(format!(
                "File too large: {} bytes (max {} MB)",
                file.bytes.len(),
                self.max_bytes / (1024 * 1024)
            ));
        }
        if !self.accepts(&file.mime_type, &file.name) {
            return Some("Selected file type is not allowed".to_string());
        }
        None
    }

    /// Whether a file input with this `accept` would offer the file: an
    /// `accept` is a comma-separated list of MIME types, `type/*`, or
    /// extensions.
    fn accepts(&self, mime_type: &str, filename: &str) -> bool {
        let mime_type = mime_type.trim().to_lowercase();
        let filename = filename.to_lowercase();
        for token in self.accept.split(',').map(|token| token.trim().to_lowercase()) {
            if token.is_empty() {
                continue;
            }
            if token == "*/*" {
                return true;
            }
            if let Some(kind) = token.strip_suffix("/*") {
                if mime_type.starts_with(&format!("{kind}/")) {
                    return true;
                }
            } else if token.starts_with('.') {
                if filename.ends_with(&token) {
                    return true;
                }
            } else if mime_type == token {
                return true;
            }
        }
        false
    }

    /// True when every non-empty token in `accept` targets an image MIME type
    /// (`image/*`, `image/png`, …) or common image extension (`.png`, `.jpg`, …).
    #[cfg_attr(not(any(feature = "mobile_platform", test)), allow(dead_code))]
    pub fn is_image_only(&self) -> bool {
        const IMAGE_EXTS: &[&str] = &[
            ".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif", ".bmp", ".svg", ".heic", ".heif",
        ];
        let mut saw_any = false;
        for token in self.accept.split(',').map(|t| t.trim().to_ascii_lowercase()) {
            if token.is_empty() {
                continue;
            }
            saw_any = true;
            if !(token.starts_with("image/") || IMAGE_EXTS.contains(&token.as_str())) {
                return false;
            }
        }
        saw_any
    }
}

thread_local! {
    static NEXT_PICKER_ID: Cell<u32> = const { Cell::new(0) };
}

/// Asks the user for a file. Made with [`use_file_picker`].
#[derive(Clone, Copy)]
pub struct FilePicker {
    /// The id of the page's file input.
    input_id: Signal<String>,
}

impl FilePicker {
    /// The id for the hidden `<input type="file" accept="…">` the page holds
    /// for this picker, whose `onchange` is [`Self::take_input`]. On the web
    /// [`Self::pick`] clicks that input; elsewhere it is never shown.
    pub fn input_id(&self) -> String {
        self.input_id.read().clone()
    }

    /// Open the picker and hand `on_picked` the file, or the reason there is
    /// none. A file outside `spec` is refused with a message. When the user
    /// backs out of the system's picker there is no answer at all.
    pub fn pick(&self, spec: FileSpec, on_picked: impl Fn(FilePicked) + Clone + 'static) {
        #[cfg(feature = "web")]
        {
            use wasm_bindgen::JsCast;

            // The input's `onchange` does the reading, with these.
            let _ = (&spec, &on_picked);
            self.clear();
            if let Some(input) = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.get_element_by_id(&self.input_id()))
                .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok())
            {
                input.click();
            }
        }
        #[cfg(all(feature = "native", not(feature = "mobile_platform")))]
        {
            spawn(async move {
                let Some(handle) =
                    crate::platform::download::pick_file_dialog("Select file", None)
                else {
                    return;
                };
                let name = handle
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("file")
                    .to_string();
                let path = handle.as_path().to_path_buf();
                let read = tokio::task::spawn_blocking(move || std::fs::read(path)).await;
                on_picked(match read {
                    Ok(Ok(bytes)) => {
                        let file = PickedFile {
                            name: name.clone(),
                            bytes,
                            mime_type: mime_type_from_filename(&name).to_string(),
                        };
                        spec.refusal(&file).map_or(Ok(file), Err)
                    }
                    Ok(Err(error)) => Err(format!("Failed to read the file: {error}")),
                    Err(error) => Err(format!("Failed to read the file: {error}")),
                });
            });
        }
        #[cfg(feature = "mobile_platform")]
        {
            spawn(async move {
                let picked = if spec.is_image_only() {
                    crate::platform::mobile::pick_image().await
                } else {
                    crate::platform::mobile::pick_file().await
                };
                let answer = match picked {
                    Ok((bytes, mime_type)) => {
                        let extension = mime_type
                            .split('/')
                            .nth(1)
                            .map(|part| part.split(';').next().unwrap_or("bin"))
                            .unwrap_or("bin");
                        let file = PickedFile {
                            name: format!("attachment.{extension}"),
                            bytes,
                            mime_type,
                        };
                        spec.refusal(&file).map_or(Ok(file), Err)
                    }
                    Err(error) => Err(error),
                };
                on_picked(answer);
            });
        }
        #[cfg(not(any(feature = "web", all(feature = "native", not(feature = "mobile_platform")), feature = "mobile_platform")))]
        {
            let _ = (spec, on_picked);
        }
    }

    /// Open the picker for multiple files and hand `on_picked` every chosen
    /// file (validated independently against `spec`).
    ///
    /// On web, clicks the hidden `<input type="file" multiple>` whose `onchange`
    /// calls [`Self::take_input_multiple`]. On desktop, runs
    /// `pick_files_dialog` off the UI thread and reads each chosen file via
    /// `spawn_blocking`. On Android, delegates to the single-file native picker.
    pub fn pick_multiple(
        &self,
        spec: FileSpec,
        on_picked: impl Fn(Vec<FilePicked>) + Clone + 'static,
    ) {
        #[cfg(feature = "web")]
        {
            use wasm_bindgen::JsCast;

            let _ = (&spec, &on_picked);
            self.clear();
            if let Some(input) = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.get_element_by_id(&self.input_id()))
                .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok())
            {
                input.click();
            }
        }
        #[cfg(all(feature = "native", not(feature = "mobile_platform")))]
        {
            spawn(async move {
                let paths =
                    crate::platform::download::pick_files_dialog("Select files", None).await;
                if paths.is_empty() {
                    return;
                }
                let mut results = Vec::with_capacity(paths.len());
                for path in paths {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string();
                    let read = tokio::task::spawn_blocking(move || std::fs::read(path)).await;
                    let answer = match read {
                        Ok(Ok(bytes)) => {
                            let file = PickedFile {
                                name: name.clone(),
                                bytes,
                                mime_type: mime_type_from_filename(&name).to_string(),
                            };
                            spec.refusal(&file).map_or(Ok(file), Err)
                        }
                        Ok(Err(error)) => Err(format!("Failed to read {name}: {error}")),
                        Err(error) => Err(format!("Failed to read {name}: {error}")),
                    };
                    results.push(answer);
                }
                on_picked(results);
            });
        }
        #[cfg(feature = "mobile_platform")]
        {
            self.pick(spec, move |single| on_picked(vec![single]));
        }
        #[cfg(not(any(
            feature = "web",
            all(feature = "native", not(feature = "mobile_platform")),
            feature = "mobile_platform"
        )))]
        {
            let _ = (spec, on_picked);
        }
    }

    /// For the file input's `onchange`: the file chosen there, under `spec`.
    pub fn take_input(&self, spec: FileSpec, on_picked: impl Fn(FilePicked) + Clone + 'static) {
        let input_id = self.input_id();
        spawn(async move {
            let picked = read_input_file(&input_id).await;
            on_picked(match picked {
                Ok(file) => spec.refusal(&file).map_or(Ok(file), Err),
                Err(error) => Err(error),
            });
        });
    }

    /// For a `<input type="file" multiple>`'s `onchange`: reads all selected
    /// files on web under `spec` (each validated independently).
    pub fn take_input_multiple(
        &self,
        spec: FileSpec,
        on_picked: impl Fn(Vec<FilePicked>) + Clone + 'static,
    ) {
        let input_id = self.input_id();
        spawn(async move {
            let picked = read_input_files(&input_id).await;
            let validated = picked
                .into_iter()
                .map(|res| match res {
                    Ok(file) => spec.refusal(&file).map_or(Ok(file), Err),
                    Err(err) => Err(err),
                })
                .collect();
            on_picked(validated);
        });
    }

    /// Forget the last choice, so that choosing the same file again is a
    /// change the input reports.
    pub fn clear(&self) {
        #[cfg(feature = "web")]
        {
            use wasm_bindgen::JsCast;

            if let Some(input) = web_sys::window()
                .and_then(|window| window.document())
                .and_then(|document| document.get_element_by_id(&self.input_id()))
                .and_then(|element| element.dyn_into::<web_sys::HtmlInputElement>().ok())
            {
                input.set_value("");
            }
        }
    }
}

/// The file in the page's file input.
#[cfg(feature = "web")]
async fn read_input_file(input_id: &str) -> FilePicked {
    use js_sys::{ArrayBuffer, Uint8Array};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let window = web_sys::window().ok_or("No window")?;
    let document = window.document().ok_or("No document")?;
    let element = document
        .get_element_by_id(input_id)
        .ok_or("File input not found")?;
    let input: web_sys::HtmlInputElement =
        element.dyn_into().map_err(|_| "Not an input element")?;
    let file = input
        .files()
        .and_then(|files| files.get(0))
        .ok_or("No file selected")?;
    let buffer = JsFuture::from(file.array_buffer())
        .await
        .map_err(|_| "Failed to read file")?;
    let buffer: ArrayBuffer = buffer.dyn_into().map_err(|_| "Not an ArrayBuffer")?;
    Ok(PickedFile {
        name: file.name(),
        bytes: Uint8Array::new(&buffer).to_vec(),
        mime_type: file.type_(),
    })
}

#[cfg(not(feature = "web"))]
async fn read_input_file(_input_id: &str) -> FilePicked {
    Err("File upload is not supported on this platform".to_string())
}

/// All files currently selected in a `<input type="file" multiple>` on web.
#[cfg(feature = "web")]
async fn read_input_files(input_id: &str) -> Vec<FilePicked> {
    use js_sys::{ArrayBuffer, Uint8Array};
    use wasm_bindgen::JsCast;
    use wasm_bindgen_futures::JsFuture;

    let Some(input) = web_sys::window()
        .and_then(|w| w.document())
        .and_then(|d| d.get_element_by_id(input_id))
        .and_then(|el| el.dyn_into::<web_sys::HtmlInputElement>().ok())
    else {
        return vec![Err("File input not found".to_string())];
    };
    let Some(files) = input.files() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(files.length() as usize);
    for idx in 0..files.length() {
        let Some(file) = files.get(idx) else {
            continue;
        };
        let res = match JsFuture::from(file.array_buffer()).await {
            Ok(val) => match val.dyn_into::<ArrayBuffer>() {
                Ok(buf) => Ok(PickedFile {
                    name: file.name(),
                    bytes: Uint8Array::new(&buf).to_vec(),
                    mime_type: file.type_(),
                }),
                Err(_) => Err("Failed to decode file buffer".to_string()),
            },
            Err(_) => Err("Failed to read file".to_string()),
        };
        out.push(res);
    }
    out
}

#[cfg(not(feature = "web"))]
async fn read_input_files(_input_id: &str) -> Vec<FilePicked> {
    vec![Err("File upload is not supported on this platform".to_string())]
}

/// A picker for one place in the page.
pub fn use_file_picker() -> FilePicker {
    let input_id = use_signal(|| {
        format!(
            "file-picker-{}",
            NEXT_PICKER_ID.with(|next| {
                let id = next.get();
                next.set(id.wrapping_add(1));
                id
            })
        )
    });
    FilePicker { input_id }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGES: FileSpec = FileSpec {
        accept: "image/*,.gif",
        max_bytes: 10,
    };

    fn file(name: &str, mime_type: &str, size: usize) -> PickedFile {
        PickedFile {
            name: name.to_string(),
            bytes: vec![0; size],
            mime_type: mime_type.to_string(),
        }
    }

    /// A spec takes what its `accept` lists, in each of the three ways a file
    /// input can list it, and refuses the rest.
    #[test]
    fn a_spec_takes_what_its_accept_lists() {
        assert!(IMAGES.accepts("image/png", "a.png"));
        assert!(IMAGES.accepts("application/octet-stream", "A.GIF"));
        assert!(!IMAGES.accepts("video/mp4", "a.mp4"));
        assert!(!IMAGES.accepts("text/plain", "a.gif.txt"));
        assert!(IMAGES.is_image_only());
        assert!(!(FileSpec { accept: "image/*,video/*", max_bytes: 10 }).is_image_only());
        assert!(!(FileSpec { accept: "*/*", max_bytes: 10 }).is_image_only());
        assert!(!(FileSpec { accept: "", max_bytes: 10 }).is_image_only());
        let any = FileSpec {
            accept: "*/*",
            max_bytes: 10,
        };
        assert!(any.accepts("anything/x", "anything"));
        assert!(any.accepts("", "no-extension"));
        let exact = FileSpec {
            accept: "application/pdf, audio/mpeg",
            max_bytes: 10,
        };
        assert!(exact.accepts("Audio/MPEG", "x.mp3"));
        assert!(exact.accepts("application/pdf", "x"));
        assert!(!exact.accepts("application/json", "x.json"));
    }

    /// A file over the limit is refused with a message that says the limit.
    #[test]
    fn a_file_over_the_limit_is_refused() {
        let big = file("a.png", "image/png", 11);
        let message = IMAGES.refusal(&big).expect("refused");
        assert!(message.starts_with("File too large: 11 bytes"), "{message}");
        assert!(IMAGES.refusal(&file("a.png", "image/png", 10)).is_none());
        assert_eq!(
            IMAGES.refusal(&file("a.txt", "text/plain", 1)).as_deref(),
            Some("Selected file type is not allowed")
        );
    }
}
