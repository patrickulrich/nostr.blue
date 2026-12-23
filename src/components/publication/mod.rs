//! Publication components (NKBIP-01 / NKBIP-02 / NKBIP-08)
//!
//! Cards, progressive section & TOC navigation, cross-platform export menu,
//! NKBIP-02 "Related via Embeddings" panel, and unified AsciiDoc/Djot/Markdown rendering.
pub mod asciidoc_content;
pub mod card;
pub mod download_menu;
pub mod related_embeddings;
pub mod section;
pub mod toc;

pub use asciidoc_content::{AsciiDocContent, CitationMetadata, WikilinksList};
pub use card::{PublicationCardCompact, PublicationCardSkeleton, PublicationGrid};
pub use download_menu::PublicationDownloadMenu;
pub use related_embeddings::RelatedEmbeddingsPanel;
pub use section::{
    PublicationSectionContent, PublicationSectionSkeleton, SectionMetadata, SectionNavigation,
    SectionOutline,
};
pub use toc::{
    PublicationProgress, PublicationTocDynamic, PublicationTocHorizontal, PublicationTocSkeleton,
};
