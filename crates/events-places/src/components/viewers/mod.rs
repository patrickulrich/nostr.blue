pub use nostrblue_shared_ui::components::viewer_shell;
pub use nostrblue_shared_ui::components::viewer_shell::{ViewerHeader, ViewerShell};

pub mod availability_viewer;
pub mod calendar_collection_viewer;
pub mod calendar_event_viewer;
#[cfg(feature = "places")]
pub mod place_viewer;

pub use availability_viewer::AvailabilityViewer;
pub use calendar_collection_viewer::CalendarCollectionViewer;
pub use calendar_event_viewer::CalendarEventViewer;
#[cfg(feature = "places")]
pub use place_viewer::PlaceViewer;
