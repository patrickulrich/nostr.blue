//! Intentional empty stub for OpenMLS's unused optional `openmls_sqlite_storage`
//! dependency (never enabled because `nostrblue-marmot` supplies its own unified
//! `MarmotEngineStorage`), working around Cargo resolver issue #10801 where weak
//! feature syntax (`openmls_sqlite_storage?/draft-ietf-mls-pq-ciphersuites`) still
//! resolves `rusqlite 0.41` (`libsqlite3-sys 0.39`) against the workspace's
//! `rusqlite 0.38` (`libsqlite3-sys 0.36`, pinned by `nostr-sqlite 0.45`).
