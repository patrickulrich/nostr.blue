//! First-class NIP-5A Static Sites & NIP-5D Interactive Napplets routes:
//! - `/sites` (`SitesHome`)
//! - `/sites/open/:address` (`SiteBrowser`)
//! - `/sites/new` (`SiteNew`)

pub mod site_browser;
pub mod site_new;
pub mod sites_home;

pub use site_browser::SiteBrowser;
pub use site_new::SiteNew;
pub use sites_home::SitesHome;
