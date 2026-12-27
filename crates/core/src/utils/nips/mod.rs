#[cfg(feature = "chess")]
pub use nostrblue_protocol::nips::chess;
#[allow(unused_imports)]
pub use nostrblue_protocol::attestations;
pub use nostrblue_protocol::nips::{
    nip101e, nip19, nip36, nip48, nip49, nip52, nip53, nip54, nip57_private, nip66, nip73,
    zap_poll,
};

pub mod dip03;
pub mod nip19_urls;
pub mod nip57_verify;
pub mod nip58;
pub mod nip84;
pub mod nip89;
pub mod nip98;
pub mod nip99;
pub mod nipa3;
