pub use nostrblue_core::map_query::MapQuery;
pub use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;

#[cfg(feature = "places")]
pub mod deflock;
pub mod events;
pub mod maps;
#[cfg(feature = "places")]
pub mod places;

pub mod sidebar {
    pub use nostrblue_shared_ui::ports::MobileMenuAvatarTrigger;
}

#[cfg(feature = "places")]
pub use deflock::DeflockHome;
pub use events::{Calendar, CalendarEventDetail, CalendarEventNew, Events};
pub use maps::Maps;
#[cfg(feature = "places")]
pub use places::{OsmPlace, PlaceGuide, PlacesHome, PlacesMap};
