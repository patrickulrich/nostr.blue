// Compile-time exclusivity guard: ensure exactly one platform is enabled
#[cfg(all(feature = "web", feature = "desktop"))]
compile_error!("Cannot enable both 'web' and 'desktop' features");

#[cfg(all(feature = "web", feature = "mobile_platform"))]
compile_error!("Cannot enable both 'web' and 'mobile' features");

#[cfg(all(feature = "desktop", feature = "mobile_platform"))]
compile_error!("Cannot enable both 'desktop' and 'mobile' features");

#[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
compile_error!("Must enable exactly one of 'web', 'desktop', or 'mobile' feature");

pub mod android_push;
pub mod clipboard;
pub mod dom;
pub mod download;
pub mod logging;
pub mod perf;
pub mod editor_dom;
pub mod future;
pub mod indexeddb;
pub mod http;
pub mod lightning;
pub mod media_session;
pub mod memory_pressure;
pub mod os_notify;
pub mod payto;
pub mod privacy_lock;
pub mod secure_storage;
pub mod spawn;
pub mod storage;
pub mod timer;
pub mod timestamp;
pub mod timezone;
pub mod tts;
pub mod wake_lock;
#[cfg(all(feature = "web", target_arch = "wasm32"))]
pub mod web_image;
pub mod web_share_target;
pub mod webrtc;

pub use lightning::{open_lightning_invoice, pay_webln, webln_available};

#[cfg(feature = "mobile_platform")]
pub mod android_connectivity;

#[cfg(feature = "mobile_platform")]
pub mod android_intents;

#[cfg(feature = "mobile_platform")]
pub mod android_jni;

#[cfg(feature = "mobile_platform")]
pub mod android_signer;
#[cfg(feature = "mobile_platform")]
pub use android_signer::{IntentPollResult, Nip55Signer};

#[cfg(feature = "mobile_platform")]
pub mod mobile;
#[cfg(feature = "mobile_platform")]
pub use mobile::download_file;

#[cfg(feature = "mobile_platform")]
pub mod android_health;

#[cfg(feature = "mobile_platform")]
pub mod android_media;

#[cfg(feature = "mobile_platform")]
pub mod pip;

pub mod geolocation;
pub mod external_nav;
pub mod map;
pub mod mpris;

#[cfg(feature = "desktop")]
pub mod desktop_commands;

#[cfg(feature = "desktop")]
pub mod desktop_linux;

#[cfg(feature = "native")]
pub mod webview_proxy;
