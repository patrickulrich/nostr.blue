//! Native encrypted SQLite persistence backend for [`crate::mdk_storage::MarmotEngineStorage`]
//! and decrypted Marmot chat timelines.
//!
//! Uses workspace `rusqlite 0.38` (bundled SQLite, zero OpenSSL) in WAL mode with
//! per-row `ChaCha20-Poly1305` encryption keyed by a random 32-byte per-account DEK
//! held in OS Keyring / Android Keystore (`nostrblue_platform::secure_storage`).

#![cfg(not(target_arch = "wasm32"))]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use nostrblue_protocol::marmot_types::{
    DecryptedMarmotMessage, LoadedMarmotPartitions, StoragePartitionOp,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const AAD_PREFIX: &str = "nostrblue:marmot-mdk-v1:";
const ACCOUNT_PARTITION_KEY: &str = "account";
const GROUP_PARTITION_PREFIX: &str = "group:";
const GROUP_ANCHORS_PARTITION_PREFIX: &str = "group_anchors:";

#[cfg(unix)]
fn enforce_private_file_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        if perms.mode() & 0o777 != 0o600 {
            perms.set_mode(0o600);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

#[cfg(unix)]
fn enforce_sqlite_sidecar_modes(db_path: &Path) {
    enforce_private_file_mode(db_path);
    for suffix in ["-wal", "-shm"] {
        let mut os = db_path.as_os_str().to_os_string();
        os.push(suffix);
        let sidecar = std::path::PathBuf::from(os);
        if sidecar.exists() {
            enforce_private_file_mode(&sidecar);
        }
    }
}

pub struct NativeMarmotStore {
    conn: Connection,
    account_pubkey_hex: String,
    dek: Zeroizing<[u8; 32]>,
    db_path: Option<PathBuf>,
    last_committed_seq: HashMap<String, u64>,
}

impl NativeMarmotStore {
    /// Open or create `<path>` encrypted with `dek` (32-byte random per-account DEK).
    pub fn open(
        path: &Path,
        account_pubkey_hex: &str,
        dek: [u8; 32],
    ) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(true).mode(0o700);
                builder
                    .create(parent)
                    .map_err(|e| format!("Failed creating Marmot DB directory: {e}"))?;
            }
            #[cfg(not(unix))]
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating Marmot DB directory: {e}"))?;
        }
        // Pre-create DB file with mode 0600 before SQLite opens it to eliminate
        // the post-open `chmod` TOCTOU window on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let _ = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(false)
                .mode(0o600)
                .open(path);
            enforce_private_file_mode(path);
        }
        let conn = Connection::open(path)
            .map_err(|e| format!("Failed opening Marmot SQLite DB: {e}"))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS partitions (
                 pkey TEXT PRIMARY KEY,
                 nonce BLOB NOT NULL,
                 ciphertext BLOB NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS chat_messages (
                 group_id TEXT NOT NULL,
                 event_id TEXT NOT NULL,
                 kind INTEGER NOT NULL,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER,
                 nonce BLOB NOT NULL,
                 ciphertext BLOB NOT NULL,
                 PRIMARY KEY (group_id, event_id)
             );
             CREATE INDEX IF NOT EXISTS idx_chat_messages_group_time
                 ON chat_messages (group_id, created_at ASC);
             CREATE INDEX IF NOT EXISTS idx_chat_messages_expires
                 ON chat_messages (expires_at) WHERE expires_at IS NOT NULL;",
        )
        .map_err(|e| format!("Failed initializing Marmot SQLite schema: {e}"))?;
        #[cfg(unix)]
        enforce_sqlite_sidecar_modes(path);

        Ok(Self {
            conn,
            account_pubkey_hex: account_pubkey_hex.to_ascii_lowercase(),
            dek: Zeroizing::new(dek),
            db_path: Some(path.to_path_buf()),
            last_committed_seq: HashMap::new(),
        })
    }

    /// Open an in-memory encrypted store for unit/integration tests.
    pub fn open_in_memory(account_pubkey_hex: &str, dek: [u8; 32]) -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("Failed opening in-memory Marmot SQLite DB: {e}"))?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS partitions (
                 pkey TEXT PRIMARY KEY,
                 nonce BLOB NOT NULL,
                 ciphertext BLOB NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS chat_messages (
                 group_id TEXT NOT NULL,
                 event_id TEXT NOT NULL,
                 kind INTEGER NOT NULL,
                 created_at INTEGER NOT NULL,
                 expires_at INTEGER,
                 nonce BLOB NOT NULL,
                 ciphertext BLOB NOT NULL,
                 PRIMARY KEY (group_id, event_id)
             );
             CREATE INDEX IF NOT EXISTS idx_chat_messages_group_time
                 ON chat_messages (group_id, created_at ASC);
             CREATE INDEX IF NOT EXISTS idx_chat_messages_expires
                 ON chat_messages (expires_at) WHERE expires_at IS NOT NULL;",
        )
        .map_err(|e| format!("Failed initializing in-memory Marmot SQLite schema: {e}"))?;
        Ok(Self {
            conn,
            account_pubkey_hex: account_pubkey_hex.to_ascii_lowercase(),
            dek: Zeroizing::new(dek),
            db_path: None,
            last_committed_seq: HashMap::new(),
        })
    }

    fn enforce_sidecars_if_file_backed(&self) {
        #[cfg(unix)]
        if let Some(ref path) = self.db_path {
            enforce_sqlite_sidecar_modes(path);
        }
    }

    pub fn account_pubkey_hex(&self) -> &str {
        &self.account_pubkey_hex
    }

    fn seal(&self, aad_key: &str, plaintext: &[u8]) -> Result<([u8; 12], Vec<u8>), String> {
        let mut nonce = [0u8; 12];
        getrandom::getrandom(&mut nonce)
            .map_err(|e| format!("OS entropy unavailable for SQLite seal: {e}"))?;
        let aad = format!("{AAD_PREFIX}{}:{aad_key}", self.account_pubkey_hex);
        let cipher = ChaCha20Poly1305::new(self.dek.as_ref().into());
        let ciphertext = cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| "Marmot partition AEAD encryption failed".to_string())?;
        Ok((nonce, ciphertext))
    }

    fn open_row(&self, aad_key: &str, nonce: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, String> {
        if nonce.len() != 12 {
            return Err(format!("Invalid Marmot DB nonce length for `{aad_key}`"));
        }
        let aad = format!("{AAD_PREFIX}{}:{aad_key}", self.account_pubkey_hex);
        let cipher = ChaCha20Poly1305::new(self.dek.as_ref().into());
        cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: ciphertext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| format!("Marmot partition AEAD decryption failed for `{aad_key}`"))
    }

    /// Load and decrypt every persisted account & group partition.
    pub fn load_all_partitions(&self) -> Result<LoadedMarmotPartitions, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT pkey, nonce, ciphertext FROM partitions ORDER BY pkey")
            .map_err(|e| format!("Failed preparing partition load: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(|e| format!("Failed querying Marmot partitions: {e}"))?;

        let mut loaded = LoadedMarmotPartitions::default();
        for row in rows {
            let (pkey, nonce, ciphertext) =
                row.map_err(|e| format!("Failed reading Marmot partition row: {e}"))?;
            let plain = self.open_row(&pkey, &nonce, &ciphertext)?;
            let b64 = BASE64_STANDARD.encode(&plain);
            if pkey == ACCOUNT_PARTITION_KEY {
                loaded.account_b64 = Some(b64);
            } else if let Some(gid_hex) = pkey.strip_prefix(GROUP_PARTITION_PREFIX) {
                loaded.groups.push((gid_hex.to_string(), b64));
            } else if let Some(gid_hex) = pkey.strip_prefix(GROUP_ANCHORS_PARTITION_PREFIX) {
                loaded.group_anchors.push((gid_hex.to_string(), b64));
            }
        }
        Ok(loaded)
    }

    /// Coalesce duplicate `partition_key` ops within one batch, retaining only
    /// the op with the highest `export_seq` (later op wins on equal `export_seq`,
    /// including `0`) so a single batch can never apply an older sequence after
    /// a newer one or execute both a PUT and DELETE for the same partition.
    pub fn coalesce_partition_ops(ops: &[StoragePartitionOp]) -> Vec<&StoragePartitionOp> {
        let mut best: HashMap<String, (u64, usize, &StoragePartitionOp)> =
            HashMap::with_capacity(ops.len());
        for (idx, op) in ops.iter().enumerate() {
            let pkey = op.partition_key();
            let seq = op.export_seq();
            match best.get_mut(&pkey) {
                Some(entry) => {
                    if seq >= entry.0 {
                        *entry = (seq, idx, op);
                    }
                }
                None => {
                    best.insert(pkey, (seq, idx, op));
                }
            }
        }
        let mut winners: Vec<(usize, &StoragePartitionOp)> = best
            .into_values()
            .map(|(_, idx, op)| (idx, op))
            .collect();
        winners.sort_by_key(|(idx, _)| *idx);
        winners.into_iter().map(|(_, op)| op).collect()
    }

    /// Atomically commit all dirty `StoragePartitionOp`s inside one `BEGIN IMMEDIATE` transaction,
    /// coalescing duplicate `partition_key` ops (keeping highest `export_seq`) and dropping any
    /// stale full-partition op whose non-zero `export_seq` was superseded by a newer committed write.
    pub fn apply_partition_ops(
        &mut self,
        ops: &[StoragePartitionOp],
        now_secs: u64,
    ) -> Result<(), String> {
        if ops.is_empty() {
            return Ok(());
        }
        let coalesced = Self::coalesce_partition_ops(ops);
        let mut prepared_puts: Vec<(String, [u8; 12], Vec<u8>)> = Vec::new();
        let mut prepared_deletes: Vec<String> = Vec::new();
        let mut seq_advances: Vec<(String, u64)> = Vec::new();
        for op in coalesced {
            let pkey = op.partition_key();
            let seq = op.export_seq();
            if seq > 0
                && self
                    .last_committed_seq
                    .get(&pkey)
                    .is_some_and(|&prev| seq <= prev)
            {
                continue;
            }
            match op {
                StoragePartitionOp::PutAccount { bytes_b64, .. } => {
                    let raw = BASE64_STANDARD
                        .decode(bytes_b64.as_bytes())
                        .map_err(|e| format!("Invalid account partition base64: {e}"))?;
                    let (nonce, ct) = self.seal(ACCOUNT_PARTITION_KEY, &raw)?;
                    prepared_puts.push((ACCOUNT_PARTITION_KEY.to_string(), nonce, ct));
                }
                StoragePartitionOp::PutGroup {
                    group_id_hex,
                    bytes_b64,
                    ..
                } => {
                    let raw = BASE64_STANDARD
                        .decode(bytes_b64.as_bytes())
                        .map_err(|e| format!("Invalid group partition base64: {e}"))?;
                    let key = format!("{GROUP_PARTITION_PREFIX}{group_id_hex}");
                    let (nonce, ct) = self.seal(&key, &raw)?;
                    prepared_puts.push((key, nonce, ct));
                }
                StoragePartitionOp::DeleteGroup { group_id_hex, .. } => {
                    prepared_deletes.push(format!("{GROUP_PARTITION_PREFIX}{group_id_hex}"));
                }
                StoragePartitionOp::PutGroupAnchors {
                    group_id_hex,
                    bytes_b64,
                    ..
                } => {
                    let raw = BASE64_STANDARD
                        .decode(bytes_b64.as_bytes())
                        .map_err(|e| format!("Invalid group anchors partition base64: {e}"))?;
                    let key = format!("{GROUP_ANCHORS_PARTITION_PREFIX}{group_id_hex}");
                    let (nonce, ct) = self.seal(&key, &raw)?;
                    prepared_puts.push((key, nonce, ct));
                }
                StoragePartitionOp::DeleteGroupAnchors { group_id_hex, .. } => {
                    prepared_deletes
                        .push(format!("{GROUP_ANCHORS_PARTITION_PREFIX}{group_id_hex}"));
                }
            }
            if seq > 0 {
                seq_advances.push((pkey, seq));
            }
        }
        if prepared_puts.is_empty() && prepared_deletes.is_empty() {
            return Ok(());
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("Failed beginning Marmot SQLite tx: {e}"))?;
        for (pkey, nonce, ct) in prepared_puts {
            tx.execute(
                "INSERT INTO partitions (pkey, nonce, ciphertext, updated_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(pkey) DO UPDATE SET
                    nonce = excluded.nonce,
                    ciphertext = excluded.ciphertext,
                    updated_at = excluded.updated_at",
                params![pkey, nonce.as_slice(), ct.as_slice(), now_secs as i64],
            )
            .map_err(|e| format!("Failed writing Marmot partition: {e}"))?;
        }
        for pkey in prepared_deletes {
            tx.execute("DELETE FROM partitions WHERE pkey = ?1", params![pkey])
                .map_err(|e| format!("Failed deleting Marmot partition: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("Failed committing Marmot partition tx: {e}"))?;
        for (pkey, seq) in seq_advances {
            let entry = self.last_committed_seq.entry(pkey).or_insert(0);
            if seq > *entry {
                *entry = seq;
            }
        }
        self.enforce_sidecars_if_file_backed();
        Ok(())
    }

    /// Persist decrypted timeline messages for a group atomically, preserving
    /// durable `content_scrubbed` expired tombstones so relay backfill / replay
    /// can never resurrect an expired disappearing message (`W2-P1-14`).
    pub fn upsert_chat_messages(&mut self, messages: &[DecryptedMarmotMessage]) -> Result<(), String> {
        if messages.is_empty() {
            return Ok(());
        }
        // Check existing rows first so already-scrubbed expired tombstones are
        // never overwritten by replayed non-scrubbed messages.
        let mut to_write: Vec<&DecryptedMarmotMessage> = Vec::with_capacity(messages.len());
        {
            let mut check_stmt = self
                .conn
                .prepare("SELECT nonce, ciphertext FROM chat_messages WHERE group_id = ?1 AND event_id = ?2")
                .map_err(|e| format!("Failed preparing tombstone check query: {e}"))?;
            for msg in messages {
                if !msg.is_content_scrubbed() {
                    let existing_row: Option<(Vec<u8>, Vec<u8>)> = check_stmt
                        .query_row(params![&msg.mls_group_id_hex, &msg.event_id], |row| {
                            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
                        })
                        .optional()
                        .map_err(|e| format!("Failed checking existing Marmot message row: {e}"))?;
                    if let Some((nonce, ct)) = existing_row {
                        let aad_key = format!("msg:{}:{}", msg.mls_group_id_hex, msg.event_id);
                        if let Ok(plain) = self.open_row(&aad_key, &nonce, &ct)
                            && let Ok(existing) =
                                serde_json::from_slice::<DecryptedMarmotMessage>(&plain)
                            && existing.is_content_scrubbed()
                        {
                            continue;
                        }
                    }
                }
                to_write.push(msg);
            }
        }
        if to_write.is_empty() {
            return Ok(());
        }
        let mut sealed = Vec::with_capacity(to_write.len());
        for msg in to_write {
            let aad_key = format!("msg:{}:{}", msg.mls_group_id_hex, msg.event_id);
            let json = serde_json::to_vec(msg)
                .map_err(|e| format!("Failed encoding Marmot chat message: {e}"))?;
            let (nonce, ct) = self.seal(&aad_key, &json)?;
            sealed.push((msg, nonce, ct));
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("Failed starting Marmot chat message tx: {e}"))?;
        for (msg, nonce, ct) in sealed {
            tx.execute(
                "INSERT INTO chat_messages (group_id, event_id, kind, created_at, expires_at, nonce, ciphertext)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(group_id, event_id) DO UPDATE SET
                    kind = excluded.kind,
                    created_at = excluded.created_at,
                    expires_at = excluded.expires_at,
                    nonce = excluded.nonce,
                    ciphertext = excluded.ciphertext",
                params![
                    msg.mls_group_id_hex,
                    msg.event_id,
                    i64::from(msg.kind),
                    msg.created_at as i64,
                    msg.expires_at.map(|v| v as i64),
                    nonce.as_slice(),
                    ct.as_slice(),
                ],
            )
            .map_err(|e| format!("Failed writing Marmot chat message: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("Failed committing Marmot chat messages: {e}"))?;
        self.enforce_sidecars_if_file_backed();
        Ok(())
    }

    /// Load at most `per_group_limit` newest decrypted timeline messages per group
    /// so startup decrypts only recent windows instead of entire multi-year history.
    /// Returns `(messages_asc, has_older)` keyed by `mls_group_id_hex`.
    pub fn load_recent_chat_messages(
        &self,
        per_group_limit: usize,
    ) -> Result<HashMap<String, (Vec<DecryptedMarmotMessage>, bool)>, String> {
        let limit = per_group_limit.max(1);
        let mut group_stmt = self
            .conn
            .prepare("SELECT DISTINCT group_id FROM chat_messages")
            .map_err(|e| format!("Failed querying Marmot chat groups: {e}"))?;
        let group_ids: Vec<String> = group_stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| format!("Failed mapping Marmot chat groups: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("Failed collecting Marmot chat groups: {e}"))?;

        let mut row_stmt = self
            .conn
            .prepare(
                "SELECT event_id, nonce, ciphertext
                 FROM chat_messages
                 WHERE group_id = ?1
                 ORDER BY created_at DESC, event_id DESC
                 LIMIT ?2",
            )
            .map_err(|e| format!("Failed preparing recent Marmot message query: {e}"))?;

        let fetch_limit = (limit.saturating_add(1)) as i64;
        let mut out = HashMap::with_capacity(group_ids.len());
        for group_id in group_ids {
            let rows = row_stmt
                .query_map(params![&group_id, fetch_limit], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                })
                .map_err(|e| format!("Failed querying recent Marmot messages for `{group_id}`: {e}"))?;
            let mut raw_rows = Vec::new();
            for row in rows {
                raw_rows.push(
                    row.map_err(|e| format!("Failed reading recent Marmot message row: {e}"))?,
                );
            }
            let has_older = raw_rows.len() > limit;
            if has_older {
                raw_rows.truncate(limit);
            }
            let mut msgs = Vec::with_capacity(raw_rows.len());
            for (event_id, nonce, ct) in raw_rows.into_iter().rev() {
                let aad_key = format!("msg:{group_id}:{event_id}");
                let plain = self.open_row(&aad_key, &nonce, &ct)?;
                let msg: DecryptedMarmotMessage = serde_json::from_slice(&plain)
                    .map_err(|e| format!("Failed decoding Marmot chat message: {e}"))?;
                msgs.push(msg);
            }
            out.insert(group_id, (msgs, has_older));
        }
        Ok(out)
    }

    /// Paginate backwards through persisted group history strictly before
    /// `(before_created_at, before_event_id)`. Returns `(messages_asc, has_older)`.
    pub fn load_group_chat_messages_before(
        &self,
        group_id_hex: &str,
        before_created_at: u64,
        before_event_id: &str,
        limit: usize,
    ) -> Result<(Vec<DecryptedMarmotMessage>, bool), String> {
        let limit = limit.max(1);
        let fetch_limit = (limit.saturating_add(1)) as i64;
        let mut stmt = self
            .conn
            .prepare(
                "SELECT event_id, nonce, ciphertext
                 FROM chat_messages
                 WHERE group_id = ?1
                   AND (created_at < ?2 OR (created_at = ?2 AND event_id < ?3))
                 ORDER BY created_at DESC, event_id DESC
                 LIMIT ?4",
            )
            .map_err(|e| format!("Failed preparing paginated Marmot message query: {e}"))?;
        let rows = stmt
            .query_map(
                params![
                    group_id_hex,
                    before_created_at as i64,
                    before_event_id,
                    fetch_limit
                ],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, Vec<u8>>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                    ))
                },
            )
            .map_err(|e| format!("Failed querying paginated Marmot messages: {e}"))?;
        let mut raw_rows = Vec::new();
        for row in rows {
            raw_rows
                .push(row.map_err(|e| format!("Failed reading paginated Marmot message row: {e}"))?);
        }
        let has_older = raw_rows.len() > limit;
        if has_older {
            raw_rows.truncate(limit);
        }
        let mut msgs = Vec::with_capacity(raw_rows.len());
        for (event_id, nonce, ct) in raw_rows.into_iter().rev() {
            let aad_key = format!("msg:{group_id_hex}:{event_id}");
            let plain = self.open_row(&aad_key, &nonce, &ct)?;
            let msg: DecryptedMarmotMessage = serde_json::from_slice(&plain)
                .map_err(|e| format!("Failed decoding Marmot chat message: {e}"))?;
            msgs.push(msg);
        }
        Ok((msgs, has_older))
    }

    /// Load all persisted decrypted timeline messages grouped by `mls_group_id_hex`.
    pub fn load_all_chat_messages(&self) -> Result<Vec<DecryptedMarmotMessage>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT group_id, event_id, nonce, ciphertext
                 FROM chat_messages
                 ORDER BY created_at ASC, event_id ASC",
            )
            .map_err(|e| format!("Failed preparing Marmot chat message load: {e}"))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                ))
            })
            .map_err(|e| format!("Failed querying Marmot chat messages: {e}"))?;
        let mut out = Vec::new();
        for row in rows {
            let (group_id, event_id, nonce, ct) =
                row.map_err(|e| format!("Failed reading Marmot chat message row: {e}"))?;
            let aad_key = format!("msg:{group_id}:{event_id}");
            let plain = self.open_row(&aad_key, &nonce, &ct)?;
            let msg: DecryptedMarmotMessage = serde_json::from_slice(&plain)
                .map_err(|e| format!("Failed decoding Marmot chat message: {e}"))?;
            out.push(msg);
        }
        Ok(out)
    }

    /// Scrub expired disappearing messages (`expires_at <= now_secs`) in-place
    /// into durable `content_scrubbed` tombstones (preventing relay-backfill
    /// resurrection) and cascade-scrub edit (`1009`) / reaction (`7`) modifier
    /// edges targeting those expired messages (`W2-P1-14`).
    pub fn prune_expired_chat_messages(&mut self, now_secs: u64) -> Result<usize, String> {
        use nostrblue_protocol::marmot_types::{KIND_INNER_EDIT, KIND_INNER_REACTION};
        use std::collections::{HashMap, HashSet};

        let mut expired_rows = Vec::new();
        {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT group_id, event_id, nonce, ciphertext
                     FROM chat_messages
                     WHERE expires_at IS NOT NULL AND expires_at <= ?1",
                )
                .map_err(|e| format!("Failed querying expired Marmot messages: {e}"))?;
            let rows = stmt
                .query_map(params![now_secs as i64], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                    ))
                })
                .map_err(|e| format!("Failed mapping expired Marmot messages: {e}"))?;
            for row in rows {
                expired_rows
                    .push(row.map_err(|e| format!("Failed reading expired Marmot row: {e}"))?);
            }
        }
        if expired_rows.is_empty() {
            return Ok(0);
        }

        let mut updates: Vec<(String, String, [u8; 12], Vec<u8>)> = Vec::new();
        let mut expired_by_group: HashMap<String, HashSet<String>> = HashMap::new();
        let mut newly_scrubbed = 0usize;

        for (group_id, event_id, nonce, ct) in expired_rows {
            let aad_key = format!("msg:{group_id}:{event_id}");
            let plain = self.open_row(&aad_key, &nonce, &ct)?;
            let mut msg: DecryptedMarmotMessage = serde_json::from_slice(&plain)
                .map_err(|e| format!("Failed decoding expired Marmot message: {e}"))?;
            expired_by_group
                .entry(group_id.clone())
                .or_default()
                .insert(event_id.to_ascii_lowercase());
            if !msg.is_content_scrubbed() {
                msg.scrub_expired_in_place();
                let json = serde_json::to_vec(&msg)
                    .map_err(|e| format!("Failed encoding scrubbed tombstone: {e}"))?;
                let (new_nonce, new_ct) = self.seal(&aad_key, &json)?;
                updates.push((group_id, event_id, new_nonce, new_ct));
                newly_scrubbed += 1;
            }
        }

        // Cascade-scrub edit (`1009`) and reaction (`7`) modifier edges in the
        // same groups whose `e` tag references any expired message ID.
        for (group_id, expired_ids) in &expired_by_group {
            let mut mod_rows = Vec::new();
            {
                let mut stmt = self
                    .conn
                    .prepare(
                        "SELECT event_id, nonce, ciphertext
                         FROM chat_messages
                         WHERE group_id = ?1 AND (kind = ?2 OR kind = ?3)",
                    )
                    .map_err(|e| format!("Failed querying modifier edges for scrub: {e}"))?;
                let rows = stmt
                    .query_map(
                        params![
                            group_id,
                            i64::from(KIND_INNER_EDIT),
                            i64::from(KIND_INNER_REACTION)
                        ],
                        |row| {
                            Ok((
                                row.get::<_, String>(0)?,
                                row.get::<_, Vec<u8>>(1)?,
                                row.get::<_, Vec<u8>>(2)?,
                            ))
                        },
                    )
                    .map_err(|e| format!("Failed mapping modifier edges for scrub: {e}"))?;
                for row in rows {
                    mod_rows
                        .push(row.map_err(|e| format!("Failed reading modifier edge row: {e}"))?);
                }
            }
            for (event_id, nonce, ct) in mod_rows {
                let aad_key = format!("msg:{group_id}:{event_id}");
                let plain = self.open_row(&aad_key, &nonce, &ct)?;
                let mut msg: DecryptedMarmotMessage = serde_json::from_slice(&plain)
                    .map_err(|e| format!("Failed decoding modifier edge message: {e}"))?;
                if msg.is_content_scrubbed() {
                    continue;
                }
                let references_expired = msg.tags.iter().any(|t| {
                    t.first().map(String::as_str) == Some("e")
                        && t.get(1)
                            .is_some_and(|id| expired_ids.contains(&id.to_ascii_lowercase()))
                });
                if references_expired {
                    msg.scrub_expired_in_place();
                    let json = serde_json::to_vec(&msg)
                        .map_err(|e| format!("Failed encoding scrubbed modifier edge: {e}"))?;
                    let (new_nonce, new_ct) = self.seal(&aad_key, &json)?;
                    updates.push((group_id.clone(), event_id, new_nonce, new_ct));
                    newly_scrubbed += 1;
                }
            }
        }

        if updates.is_empty() {
            return Ok(0);
        }

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|e| format!("Failed starting expired scrub tx: {e}"))?;
        for (group_id, event_id, new_nonce, new_ct) in updates {
            tx.execute(
                "UPDATE chat_messages SET nonce = ?1, ciphertext = ?2 WHERE group_id = ?3 AND event_id = ?4",
                params![new_nonce.as_slice(), new_ct.as_slice(), group_id, event_id],
            )
            .map_err(|e| format!("Failed persisting scrubbed Marmot tombstone: {e}"))?;
        }
        tx.commit()
            .map_err(|e| format!("Failed committing scrubbed Marmot tombstones: {e}"))?;
        self.enforce_sidecars_if_file_backed();
        Ok(newly_scrubbed)
    }

    /// Delete a single persisted chat message locally ("Delete for me").
    pub fn delete_chat_message(
        &mut self,
        group_id_hex: &str,
        event_id: &str,
    ) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM chat_messages WHERE group_id = ?1 AND event_id = ?2",
                params![group_id_hex, event_id],
            )
            .map_err(|e| format!("Failed deleting Marmot chat message: {e}"))?;
        Ok(())
    }

    /// Delete all persisted chat messages for a forgotten/removed group.
    pub fn delete_group_chat_messages(&mut self, group_id_hex: &str) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM chat_messages WHERE group_id = ?1",
                params![group_id_hex],
            )
            .map_err(|e| format!("Failed deleting Marmot group chat messages: {e}"))?;
        Ok(())
    }
}
