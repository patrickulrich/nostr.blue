pub mod viewer_shell {
    pub use nostrblue_shared_ui::components::viewer_shell::*;
}

pub mod article_viewer;
pub mod citation_viewer;
pub mod directory_viewer;
pub mod publication_section_viewer;
pub mod publication_viewer;
pub mod wiki_author_viewer;
pub mod wiki_viewer;

pub use article_viewer::ArticleViewer;
pub use citation_viewer::CitationViewer;
pub use directory_viewer::DirectoryViewer;
pub use publication_section_viewer::PublicationSectionViewer;
pub use publication_viewer::PublicationViewer;
pub use wiki_author_viewer::WikiAuthorViewer;
pub use wiki_viewer::WikiViewer;
