use dioxus::prelude::ReadableExt;
use nostr_sdk::prelude::{EventBuilder, Kind, Tag};

pub const CLIENT_NAME: &str = "nostr.blue";

pub fn client_tag() -> Tag {
    Tag::custom("client", vec![CLIENT_NAME.to_string()])
}

pub fn should_publish_client_tag() -> bool {
    crate::stores::settings_store::SETTINGS
        .read()
        .publish_client_tag
}

/// Private, encrypted, authentication, and strict protocol event kinds that
/// MUST NEVER carry a NIP-89 `["client", ...]` tag.
///
/// Note: kind `16` (`GenericRepost`) is intentionally NOT excluded here
/// because public reposts may carry a client tag; private marketplace order
/// rumors omit `tag_event_builder` directly at construction.
pub fn should_skip_client_tag_for_kind(kind: Kind) -> bool {
    matches!(
        kind.as_u16(),
        4 | 5
            | 13
            | 14
            | 15
            | 62
            | 442
            | 443
            | 444
            | 445
            | 450
            | 452
            | 453
            | 454
            | 455
            | 456
            | 459
            | 460
            | 461
            | 462
            | 463
            | 490
            | 1_059
            | 1_159
            | 7_374
            | 7_375
            | 7_376
            | 10_051
            | 17_375
            | 22_242
            | 23_194
            | 24_242
            | 27_235
            | 30_078
            | 30_443
            | 31_234
    )
}

pub fn tag_event_builder_with_enabled(
    mut builder: EventBuilder,
    publish_client_tag: bool,
) -> EventBuilder {
    builder.tags.retain(|tag| tag.kind() != "client");
    if publish_client_tag && !should_skip_client_tag_for_kind(builder.kind) {
        builder.tags.push(client_tag());
    }
    builder
}

pub fn tag_event_builder(builder: EventBuilder) -> EventBuilder {
    tag_event_builder_with_enabled(builder, should_publish_client_tag())
}

pub fn strip_client_tags(tags: Vec<Tag>) -> Vec<Tag> {
    tags.into_iter()
        .filter(|tag| tag.kind() != "client")
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        client_tag, should_skip_client_tag_for_kind, strip_client_tags,
        tag_event_builder_with_enabled, CLIENT_NAME,
    };
    use crate::stores::settings_store::AppSettings;
    use nostr_sdk::prelude::{EventBuilder, FinalizeEvent, Keys, Kind};

    #[test]
    fn client_tag_uses_standard_sdk_format() {
        assert_eq!(client_tag().to_vec(), vec!["client", CLIENT_NAME]);
    }

    #[test]
    fn strip_client_tags_removes_existing_client_tags() {
        let tags = vec![
            client_tag(),
            nostr::event::Tag::identifier("demo"),
            client_tag(),
        ];

        let stripped = strip_client_tags(tags);
        assert_eq!(stripped.len(), 1);
        assert_eq!(stripped[0].clone().to_vec(), vec!["d", "demo"]);
    }

    #[test]
    fn settings_default_keeps_client_tag_enabled() {
        assert!(AppSettings::default().publish_client_tag);
    }

    #[test]
    fn explicit_tagging_flag_controls_client_tag() {
        let keys = Keys::generate();
        let tagged =
            tag_event_builder_with_enabled(EventBuilder::new(Kind::TextNote, "tagged"), true)
                .finalize(&keys)
                .unwrap();
        assert_eq!(
            tagged.tags.iter().filter(|tag| tag.kind() == "client").count(),
            1
        );

        let untagged =
            tag_event_builder_with_enabled(EventBuilder::new(Kind::TextNote, "plain"), false)
                .finalize(&keys)
                .unwrap();
        assert!(!untagged.tags.iter().any(|tag| tag.kind() == "client"));
    }

    #[test]
    fn repeated_tagging_is_idempotent_and_strips_old_client_tags() {
        let keys = Keys::generate();
        let once =
            tag_event_builder_with_enabled(EventBuilder::new(Kind::ContactList, ""), true);
        let twice = tag_event_builder_with_enabled(once, true)
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            twice.tags.iter().filter(|tag| tag.kind() == "client").count(),
            1
        );

        // Disabling the toggle strips pre-existing client tags on re-publish.
        let existing = EventBuilder::new(Kind::ContactList, "").tag(client_tag());
        let cleared = tag_event_builder_with_enabled(existing, false)
            .finalize(&keys)
            .unwrap();
        assert_eq!(
            cleared.tags.iter().filter(|tag| tag.kind() == "client").count(),
            0
        );
    }

    #[test]
    fn private_and_protocol_kinds_never_get_client_tag() {
        let keys = Keys::generate();
        for kind_num in [
            4u16, 5, 13, 14, 15, 62, 444, 445, 450, 1_059, 7_374, 7_375, 7_376, 17_375, 22_242,
            23_194, 24_242, 27_235, 30_078, 31_234,
        ] {
            let kind = Kind::from_u16(kind_num);
            assert!(should_skip_client_tag_for_kind(kind));
            let event = tag_event_builder_with_enabled(EventBuilder::new(kind, ""), true)
                .finalize(&keys)
                .unwrap();
            assert_eq!(
                event.tags.iter().filter(|tag| tag.kind() == "client").count(),
                0,
                "kind {kind_num} must not carry a client tag"
            );
        }
        // Kind 16 (GenericRepost) remains eligible.
        assert!(!should_skip_client_tag_for_kind(Kind::GenericRepost));
    }
}
