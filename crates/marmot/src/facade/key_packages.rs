use super::*;

/// Canonical periodic KeyPackage refresh minimum window after publication (`6 days`).
pub const KEY_PACKAGE_REFRESH_MIN_SECS: u64 = 6 * 24 * 60 * 60;
/// Canonical periodic KeyPackage refresh maximum window after publication (`7 days`).
pub const KEY_PACKAGE_REFRESH_MAX_SECS: u64 = 7 * 24 * 60 * 60;
/// Canonical lower bound for post-Welcome consumed KeyPackage replacement jitter (`5 s`).
pub const KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MIN_SECS: u64 = 5;
/// Canonical upper bound for post-Welcome consumed KeyPackage replacement jitter (`25 s`).
pub const KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MAX_SECS: u64 = 25;
/// Canonical maximum future clock-skew tolerance applied to KeyPackage timestamps (`+5 min`).
pub const KEY_PACKAGE_MAX_FUTURE_SKEW_SECS: u64 = 5 * 60;
/// How long (seconds) a device waits after its own device-group leaf first
/// advertises a secondary ciphersuite (`0x0020`) before publishing its first
/// derived secondary `kind 30443` KeyPackage (`slot_announcement.rs`).
pub const SECONDARY_ADVERTISEMENT_DWELL_SECS: u64 = 15 * 60;

fn normalize_relay_set(relays: &[String]) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    for raw in relays {
        let norm = raw.trim().trim_end_matches('/').to_ascii_lowercase();
        if !norm.is_empty() {
            set.insert(norm);
        }
    }
    set.into_iter().collect()
}

/// Sample a uniform KeyPackage refresh delay in `[6 days, 7 days]`.
pub fn sample_key_package_refresh_delay_secs(random_u64: u64) -> u64 {
    let span = KEY_PACKAGE_REFRESH_MAX_SECS - KEY_PACKAGE_REFRESH_MIN_SECS;
    KEY_PACKAGE_REFRESH_MIN_SECS.saturating_add(random_u64 % (span + 1))
}

/// Sample a uniform post-Welcome consumed-KeyPackage replacement jitter in `[5 s, 25 s]`.
pub fn sample_consumed_replacement_jitter_secs(random_u64: u64) -> u64 {
    let span = KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MAX_SECS
        - KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MIN_SECS;
    KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MIN_SECS.saturating_add(random_u64 % (span + 1))
}

/// Clamp a KeyPackage publication/lifecycle timestamp against future clock skew (`now + 5 min`).
pub fn clamp_future_kp_timestamp(ts: u64, now_secs: u64) -> u64 {
    if now_secs == 0 {
        return ts;
    }
    ts.min(now_secs.saturating_add(KEY_PACKAGE_MAX_FUTURE_SKEW_SECS))
}

/// Compute the canonical periodic `refresh_at` deadline: `6..=7 days` after publication,
/// clamped against future clock skew and capped at `not_after`.
pub fn compute_key_package_refresh_at(
    published_at: u64,
    not_after: u64,
    now_secs: u64,
    random_u64: u64,
) -> u64 {
    let clamped_pub = clamp_future_kp_timestamp(published_at, now_secs);
    let delay = sample_key_package_refresh_delay_secs(random_u64);
    clamped_pub.saturating_add(delay).min(not_after)
}

/// Compute when replaced KeyPackage private material (`KeyPackage` + `welcome_wrap_key`)
/// must be hard-deleted: `min(replaced_at + 24h, not_after)`.
pub fn retained_material_delete_at(replaced_at: u64, not_after: u64) -> u64 {
    replaced_at
        .saturating_add(KEY_PACKAGE_REPLACEMENT_GRACE_SECS)
        .min(not_after)
}

fn random_u64_for_kp_schedule() -> u64 {
    let mut buf = [0u8; 8];
    if getrandom::getrandom(&mut buf).is_ok() {
        u64::from_le_bytes(buf)
    } else {
        0
    }
}

impl MdkAccountSession {
    // -----------------------------------------------------------------------
    // KeyPackage formatting & generation (kind 30443 for [0x0020, 0x0001])
    // -----------------------------------------------------------------------

    pub(super) fn key_package_to_staged(
        &self,
        kp: &KeyPackage,
        created_at: u64,
    ) -> Result<StagedKeyPackageData, String> {
        let meta = key_package_metadata(kp)
            .map_err(|e| format!("failed reading KeyPackage metadata: {e}"))?;
        let slot_id = if meta.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001 {
            hex::encode(self.primary_kp_slot)
        } else {
            derive_suite_slot_hex(&self.primary_kp_slot, meta.ciphersuite)
        };

        let mls_extensions: Vec<String> = meta
            .mls_extensions
            .iter()
            .map(|id| format!("0x{id:04x}"))
            .collect();
        let mls_proposals: Vec<String> = meta
            .mls_proposals
            .iter()
            .map(|id| format!("0x{id:04x}"))
            .collect();
        let app_components: Vec<String> = meta
            .app_components
            .iter()
            .filter(|id| **id >= PRIVATE_USE_APP_COMPONENT_ID_START)
            .map(|id| format!("0x{id:04x}"))
            .collect();

        let mut tags = vec![
            vec!["d".to_string(), slot_id.clone()],
            vec!["mls_protocol_version".to_string(), "1.0".to_string()],
            vec!["i".to_string(), meta.key_package_ref_hex.clone()],
            vec![
                "mls_ciphersuite".to_string(),
                format!("0x{:04x}", meta.ciphersuite),
            ],
        ];
        if !mls_extensions.is_empty() {
            let mut tag = Vec::with_capacity(mls_extensions.len() + 1);
            tag.push("mls_extensions".to_string());
            tag.extend(mls_extensions);
            tags.push(tag);
        }
        if !mls_proposals.is_empty() {
            let mut tag = Vec::with_capacity(mls_proposals.len() + 1);
            tag.push("mls_proposals".to_string());
            tag.extend(mls_proposals);
            tags.push(tag);
        }
        if !app_components.is_empty() {
            let mut tag = Vec::with_capacity(app_components.len() + 1);
            tag.push("app_components".to_string());
            tag.extend(app_components);
            tags.push(tag);
        }
        tags.push(vec![
            "client".to_string(),
            KEY_PACKAGE_CLIENT_NAME.to_string(),
        ]);

        Ok(StagedKeyPackageData {
            kind: KIND_KEY_PACKAGE,
            content: BASE64_STANDARD.encode(kp.bytes()),
            tags,
            created_at,
            kp_ref_hex: meta.key_package_ref_hex,
            identity_pubkey_hex: self.pubkey_hex.clone(),
            ciphersuite: meta.ciphersuite,
            slot_id,
        })
    }

    pub fn list_owned_key_packages(&self, now_secs: u64) -> Vec<StagedKeyPackageData> {
        let Ok(engine) = self.engine() else {
            return Vec::new();
        };
        let Ok(owned) = engine.durably_owned_key_packages() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for kp in &owned {
            if let Ok(staged) = self.key_package_to_staged(kp, now_secs) {
                out.push(staged);
            }
        }
        // Primary classical slot (0x0001) first, then derived PQ slot (0x0020)
        // so publishers confirm primary slot availability before secondary slots.
        out.sort_by_key(|a| a.ciphersuite);
        out
    }

    pub fn list_owned_key_package_slots(&self) -> Vec<String> {
        let mut slots = Vec::new();
        for suite in OPERATED_CIPHERSUITE_IDS {
            let slot_id = if suite == CIPHERSUITE_CLASSICAL_0X0001 {
                hex::encode(self.primary_kp_slot)
            } else {
                derive_suite_slot_hex(&self.primary_kp_slot, suite)
            };
            if !slots.contains(&slot_id) {
                slots.push(slot_id);
            }
        }
        for kp in self.list_owned_key_packages(self.last_known_now_secs) {
            if !kp.slot_id.is_empty() && !slots.contains(&kp.slot_id) {
                slots.push(kp.slot_id);
            }
        }
        slots
    }

    /// Inspect durably owned KeyPackage validity + `MaintenanceStorage`
    /// `KeyPackageLifecycleState` so startup/post-Welcome can reuse/republish
    /// valid packages and rotate when missing, expired, past the `6–7d` refresh
    /// cadence, consumed, withdrawn, capability-changed, or predating a local
    /// `forget_group_local`.
    pub fn check_own_key_package_health(&self, now_secs: u64) -> MarmotOwnedKeyPackageHealth {
        self.check_own_key_package_health_for_relays(now_secs, &[])
    }

    pub fn check_own_key_package_health_for_relays(
        &self,
        now_secs: u64,
        current_relays: &[String],
    ) -> MarmotOwnedKeyPackageHealth {
        let owned_validity =
            durably_owned_key_packages_with_validity(&self.storage, ProtocolProfile::Current).ok();
        let owned_packages = self.list_owned_key_packages(now_secs);
        let primary_kp_ref_hex = owned_packages
            .iter()
            .find(|kp| kp.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001)
            .map(|kp| kp.kp_ref_hex.clone());
        let secondary_kp_ref_hex = owned_packages
            .iter()
            .find(|kp| kp.ciphersuite == CIPHERSUITE_PQ_0X0020)
            .map(|kp| kp.kp_ref_hex.clone());

        let mut soonest_expiry_secs = owned_validity
            .as_ref()
            .and_then(|v| v.changes_at.map(|ts| ts.0));
        let mut last_published_at: Option<u64> = None;
        let mut primary_published_event_id_hex: Option<String> = None;
        let mut needs_rotation =
            primary_kp_ref_hex.is_none() || secondary_kp_ref_hex.is_none();

        let check_now = now_secs.max(SystemWallClock.now().0);
        let max_forget_cutoff = self
            .storage
            .max_group_local_reset_cutoff()
            .ok()
            .flatten()
            .map(|t| t.0);

        let norm_current_relays = normalize_relay_set(current_relays);
        let mut published_relays_by_suite: Vec<(u16, Vec<String>)> = Vec::new();
        let mut needs_republish_for_relay_change = false;
        let mut secondary_published_before = false;

        for suite in OPERATED_CIPHERSUITE_IDS {
            let stored_relays = self.storage.get_kp_published_relays(suite);
            if !stored_relays.is_empty() {
                if !norm_current_relays.is_empty() && stored_relays != norm_current_relays {
                    needs_republish_for_relay_change = true;
                }
                published_relays_by_suite.push((suite, stored_relays));
            }
            if let Ok(Some(lifecycle)) = self.storage.key_package_lifecycle(suite) {
                if suite == CIPHERSUITE_PQ_0X0020
                    && (lifecycle.authored_event_id.is_some()
                        || lifecycle.current_key_package_ref.is_some())
                {
                    secondary_published_before = true;
                }
                if suite == CIPHERSUITE_CLASSICAL_0X0001
                    && let Some(ref eid) = lifecycle.authored_event_id
                {
                    primary_published_event_id_hex = Some(hex::encode(eid.as_slice()));
                }
                let published_clamped = lifecycle
                    .authored_event_created_at
                    .map(|ts| clamp_future_kp_timestamp(ts.0, check_now));
                if let Some(ts) = published_clamped {
                    last_published_at =
                        Some(last_published_at.map_or(ts, |prev| prev.max(ts)));
                    // Post-`forget_group_local` immediate rotation trigger: any
                    // KeyPackage published at or before a local group forget must rotate.
                    if max_forget_cutoff.is_some_and(|cutoff| cutoff >= ts) {
                        needs_rotation = true;
                    }
                }
                if let Some(na) = lifecycle.current_not_after {
                    soonest_expiry_secs =
                        Some(soonest_expiry_secs.map_or(na.0, |prev| prev.min(na.0)));
                    if check_now >= na.0 {
                        needs_rotation = true;
                    }
                }
                // Canonical 6–7d post-publication refresh cadence (also bounding
                // legacy `refresh_at` values that were previously set to `not_after - 7d`).
                let effective_refresh_at = match (lifecycle.refresh_at, published_clamped) {
                    (Some(ref_at), Some(pub_ts)) => {
                        Some(ref_at.0.min(pub_ts.saturating_add(KEY_PACKAGE_REFRESH_MAX_SECS)))
                    }
                    (Some(ref_at), None) => Some(ref_at.0),
                    (None, Some(pub_ts)) => Some(pub_ts.saturating_add(KEY_PACKAGE_REFRESH_MAX_SECS)),
                    (None, None) => None,
                };
                if effective_refresh_at.is_some_and(|due| check_now >= due) {
                    needs_rotation = true;
                }
                if lifecycle.slot_withdrawn_at.is_some() {
                    needs_rotation = true;
                }
                if lifecycle.current_key_package_ref.is_some()
                    && lifecycle.last_consumed_key_package_ref == lifecycle.current_key_package_ref
                {
                    needs_rotation = true;
                }
                // Immediate rotation when advertised MLS capabilities / app components
                // or device-tag capability changed since this KeyPackage was generated.
                if let Some(ref current_kp) = lifecycle.current_key_package
                    && let Ok(engine) = self.engine()
                    && engine
                        .key_package_advertises_current_capabilities_for_ciphersuite_id(
                            current_kp, suite,
                        )
                        .ok()
                        == Some(false)
                {
                    needs_rotation = true;
                }
            }
        }
        if let Some(exp) = soonest_expiry_secs
            && check_now >= exp
        {
            needs_rotation = true;
        }

        // Device-group KP slot announcement & 15-minute secondary advertisement dwell.
        let trusted_dg = self.storage.trusted_device_group_id().ok().flatten();
        let trusted_device_group_id_hex = trusted_dg.as_ref().map(|g| hex::encode(g.as_slice()));
        let mut primary_announced_in_device_group = true;
        let mut secondary_dwell_remaining_secs: Option<u64> = None;

        if let Some(ref dg_gid) = trusted_dg
            && let Ok(engine) = self.engine()
        {
            let dg_hex = hex::encode(dg_gid.as_slice());
            if let Some(ref primary_hex) = primary_kp_ref_hex
                && let Ok(primary_bytes) = hex::decode(primary_hex)
            {
                primary_announced_in_device_group = engine
                    .app_component(dg_gid, DEVICE_ROSTER_COMPONENT_ID)
                    .ok()
                    .flatten()
                    .and_then(|bytes| decode_device_roster_v1(&bytes).ok())
                    .and_then(|roster| roster.devices.get(&self.primary_kp_slot).cloned())
                    .is_some_and(|entry| {
                        entry.announced_key_package.as_deref() == Some(primary_bytes.as_slice())
                    });
            }
            if !secondary_published_before {
                let advertised = engine
                    .own_leaf_advertises_ciphersuite_id(dg_gid, CIPHERSUITE_PQ_0X0020)
                    .unwrap_or(false);
                if !advertised {
                    let _ = self
                        .storage
                        .clear_secondary_advertised_since(&dg_hex, CIPHERSUITE_PQ_0X0020);
                    secondary_dwell_remaining_secs = Some(SECONDARY_ADVERTISEMENT_DWELL_SECS);
                } else if let Ok(since) = self.storage.get_or_set_secondary_advertised_since(
                    &dg_hex,
                    CIPHERSUITE_PQ_0X0020,
                    check_now,
                ) {
                    let ends = since.saturating_add(SECONDARY_ADVERTISEMENT_DWELL_SECS);
                    if check_now < ends {
                        secondary_dwell_remaining_secs = Some(ends - check_now);
                    }
                }
            }
        }

        MarmotOwnedKeyPackageHealth {
            owned_packages,
            primary_kp_ref_hex,
            primary_published_event_id_hex,
            secondary_kp_ref_hex,
            needs_rotation,
            soonest_expiry_secs,
            last_published_at,
            published_relays_by_suite,
            needs_republish_for_relay_change,
            primary_announced_in_device_group,
            secondary_dwell_remaining_secs,
            trusted_device_group_id_hex,
        }
    }

    /// Mark all operated ciphersuites' KeyPackages as immediately due for rotation
    /// (called after `forget_group_local` so the forgotten group's wrap-key material
    /// is rotated promptly).
    pub(super) fn mark_key_packages_due_for_immediate_rotation(&mut self, now_secs: u64) {
        let clamped_now = clamp_future_kp_timestamp(now_secs, self.last_known_now_secs.max(now_secs));
        for suite in OPERATED_CIPHERSUITE_IDS {
            if let Ok(Some(mut state)) = self.storage.key_package_lifecycle(suite) {
                state.refresh_at = Some(MdkTimestamp(clamped_now));
                let _ = self.storage.put_key_package_lifecycle(suite, &state);
            }
        }
    }

    /// Hard-delete replaced KeyPackage private material (KeyPackage HPKE init key
    /// and `welcome_wrap_key`) whose 24-hour grace (`min(replaced_at + 86_400, not_after)`)
    /// has expired, calling MDK's `Engine::retire_key_package_lifecycle_material`.
    pub(super) fn retire_expired_retained_key_packages(&mut self, now_secs: u64) -> usize {
        let check_now = now_secs.max(SystemWallClock.now().0);
        let mut retired_total = 0usize;
        for suite in OPERATED_CIPHERSUITE_IDS {
            let Ok(Some(mut state)) = self.storage.key_package_lifecycle(suite) else {
                continue;
            };
            let count = self.prune_expired_retained_for_suite(suite, &mut state, check_now);
            if count > 0 {
                let _ = self.storage.put_key_package_lifecycle(suite, &state);
                retired_total += count;
            }
        }
        retired_total
    }

    fn prune_expired_retained_for_suite(
        &mut self,
        ciphersuite: u16,
        state: &mut KeyPackageLifecycleState,
        now_secs: u64,
    ) -> usize {
        let mut expired: Vec<(Option<Vec<u8>>, KeyPackage)> = Vec::new();
        let mut kept = Vec::with_capacity(state.retained_private_material.len());
        for entry in state.retained_private_material.drain(..) {
            if entry.delete_at().0 <= now_secs {
                expired.push((Some(entry.key_package_ref), entry.key_package));
            } else {
                kept.push(entry);
            }
        }
        state.retained_private_material = kept;
        if expired.is_empty() {
            return 0;
        }
        let count = expired.len();
        if let Ok(engine) = self.engine_mut() {
            let _ = engine.retire_key_package_lifecycle_material(&expired, state, ciphersuite);
        }
        count
    }

    /// Record relay-confirmed publication of one ciphersuite's `kind 30443`
    /// KeyPackage in MDK `MaintenanceStorage` (`KeyPackageLifecycleState`),
    /// scheduling canonical `6–7d` post-publish refresh and retaining the replaced
    /// KeyPackage + `welcome_wrap_key` for `min(replaced_at + 24h, not_after)`.
    pub fn record_key_package_published(
        &mut self,
        ciphersuite: u16,
        event_id_hex: &str,
        kp_ref_hex: &str,
        published_at: u64,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        self.record_key_package_published_to_relays(
            ciphersuite,
            event_id_hex,
            kp_ref_hex,
            published_at,
            &[],
        )
    }

    pub fn record_key_package_published_to_relays(
        &mut self,
        ciphersuite: u16,
        event_id_hex: &str,
        kp_ref_hex: &str,
        published_at: u64,
        published_relays: &[String],
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let normalized_ref = kp_ref_hex.trim().to_ascii_lowercase();
        let ref_bytes = hex::decode(&normalized_ref)
            .map_err(|e| format!("invalid kp_ref_hex `{kp_ref_hex}`: {e}"))?;
        let event_id_bytes = hex::decode(event_id_hex.trim())
            .map_err(|e| format!("invalid event_id_hex `{event_id_hex}`: {e}"))?;
        let slot_id = if ciphersuite == CIPHERSUITE_CLASSICAL_0X0001 {
            hex::encode(self.primary_kp_slot)
        } else {
            derive_suite_slot_hex(&self.primary_kp_slot, ciphersuite)
        };

        let now_cap = self.last_known_now_secs.max(SystemWallClock.now().0);
        let clamped_published_at = clamp_future_kp_timestamp(published_at, now_cap);

        let owned = self
            .engine()?
            .durably_owned_key_packages()
            .map_err(|e| format!("failed listing owned KeyPackages: {e}"))?;
        let matched = owned.into_iter().find_map(|kp| {
            let meta = key_package_metadata(&kp).ok()?;
            if meta.key_package_ref_hex.eq_ignore_ascii_case(&normalized_ref) {
                Some((kp, meta))
            } else {
                None
            }
        });

        let mut state = self
            .storage
            .key_package_lifecycle(ciphersuite)
            .ok()
            .flatten()
            .unwrap_or_else(|| KeyPackageLifecycleState::slot_only(slot_id.clone()));

        // Retain the prior KeyPackage private material for its 24h replacement
        // grace window so in-flight Welcomes decrypt cleanly before hard deletion.
        let is_replacing_prev =
            state.current_key_package_ref.as_deref() != Some(ref_bytes.as_slice());
        if is_replacing_prev && let Some(prev_kp) = state.current_key_package.take() {
            let prev_ref = state.current_key_package_ref.clone().unwrap_or_default();
            let prev_not_after = state
                .current_not_after
                .unwrap_or(MdkTimestamp(clamped_published_at.saturating_add(KEY_PACKAGE_REPLACEMENT_GRACE_SECS)));
            let was_consumed = !prev_ref.is_empty()
                && state.last_consumed_key_package_ref.as_deref() == Some(prev_ref.as_slice());
            if !state
                .retained_private_material
                .iter()
                .any(|r| r.key_package_ref == prev_ref)
            {
                state
                    .retained_private_material
                    .push(RetainedKeyPackagePrivateMaterial {
                        key_package: prev_kp,
                        key_package_ref: prev_ref,
                        not_after: prev_not_after,
                        replaced_at: MdkTimestamp(clamped_published_at),
                        consumed: was_consumed,
                        authored_event_id: state.authored_event_id.clone(),
                        awaiting_confirmed_replacement: false,
                    });
            }
        }
        // Any previously awaiting retained entry now has a confirmed replacement.
        for retained in &mut state.retained_private_material {
            if retained.awaiting_confirmed_replacement {
                retained.awaiting_confirmed_replacement = false;
                retained.replaced_at = MdkTimestamp(clamped_published_at);
            }
        }

        state.stable_slot_id = slot_id;
        state.phase = MaintenancePhase::Complete;
        state.current_key_package_ref = Some(ref_bytes);
        state.authored_event_id = Some(MessageId::new(event_id_bytes));
        state.authored_event_created_at = Some(MdkTimestamp(clamped_published_at));
        state.slot_withdrawn_at = None;
        state.slot_withdrawal_pending_at = None;
        if let Some((kp, meta)) = matched {
            let rand_seed = random_u64_for_kp_schedule();
            let next_refresh = compute_key_package_refresh_at(
                clamped_published_at,
                meta.not_after,
                now_cap,
                rand_seed,
            );
            state.current_key_package = Some(kp);
            state.current_not_before = Some(MdkTimestamp(meta.not_before));
            state.current_not_after = Some(MdkTimestamp(meta.not_after));
            state.refresh_at = Some(MdkTimestamp(next_refresh));
        }

        // Hard-delete any retained private KeyPackages whose 24h grace window elapsed.
        self.prune_expired_retained_for_suite(ciphersuite, &mut state, clamped_published_at);

        let norm_relays = normalize_relay_set(published_relays);
        if !norm_relays.is_empty() {
            let _ = self.storage.set_kp_published_relays(ciphersuite, norm_relays);
        }
        if ciphersuite != CIPHERSUITE_CLASSICAL_0X0001
            && let Ok(Some(dg_gid)) = self.storage.trusted_device_group_id()
        {
            let _ = self
                .storage
                .clear_secondary_advertised_since(&hex::encode(dg_gid.as_slice()), ciphersuite);
        }

        self.storage
            .put_key_package_lifecycle(ciphersuite, &state)
            .map_err(|e| format!("failed saving KeyPackageLifecycleState: {e}"))?;
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    /// Delete an unexposed private KeyPackage bundle after definite relay
    /// publication rejection so orphaned HPKE bundles do not accumulate.
    pub fn delete_key_package(
        &mut self,
        kp_ref_hex: &str,
    ) -> Result<Vec<StoragePartitionOp>, String> {
        let normalized = kp_ref_hex.trim().to_ascii_lowercase();
        let owned = self
            .engine()?
            .durably_owned_key_packages()
            .map_err(|e| format!("failed listing owned KeyPackages: {e}"))?;
        if let Some(kp) = owned.into_iter().find(|kp| {
            key_package_metadata(kp)
                .ok()
                .is_some_and(|m| m.key_package_ref_hex.eq_ignore_ascii_case(&normalized))
        }) {
            self.engine_mut()?
                .delete_key_package(&kp)
                .map_err(|e| format!("delete_key_package failed: {e}"))?;
        }
        self.storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))
    }

    pub fn generate_key_packages(
        &mut self,
        ciphersuite: Option<u16>,
        now_secs: u64,
    ) -> Result<(Vec<StagedKeyPackageData>, Vec<StoragePartitionOp>), String> {
        self.last_known_now_secs = now_secs;
        let suites: Vec<Ciphersuite> = match ciphersuite {
            Some(id) => vec![
                Ciphersuite::try_from(id)
                    .map_err(|_| format!("unsupported ciphersuite 0x{id:04x}"))?,
            ],
            None => vec![
                // Publish primary classical 0x0001 slot FIRST, then derived PQ 0x0020 slot.
                Ciphersuite::MLS_128_DHKEMX25519_AES128GCM_SHA256_Ed25519,
                Ciphersuite::try_from(CIPHERSUITE_PQ_0X0020)
                    .map_err(|_| "PQ ciphersuite 0x0020 unavailable".to_string())?,
            ],
        };

        let mut raw_kps = Vec::with_capacity(suites.len());
        {
            let engine = self.engine_mut()?;
            for suite in suites {
                let kp = engine
                    .fresh_key_package_for_ciphersuite(suite)
                    .map_err(|e| format!("failed generating KeyPackage for {suite:?}: {e}"))?;
                raw_kps.push(kp);
            }
        }

        let mut packages = Vec::with_capacity(raw_kps.len());
        for kp in &raw_kps {
            packages.push(self.key_package_to_staged(kp, now_secs)?);
        }
        let partition_ops = self
            .storage
            .take_dirty_partition_ops()
            .map_err(|e| format!("failed exporting dirty partitions: {e}"))?;
        Ok((packages, partition_ops))
    }

    // -----------------------------------------------------------------------
    // Peer KeyPackage parsing (kind 30443 / 443 + NIP-09 kind-5 filtering)
    // -----------------------------------------------------------------------

    /// Filter out peer KeyPackage events deleted by verified same-author NIP-09
    /// `kind 5` events referencing either `e` (exact event ID), `a`
    /// (`30443:<author>:<d-slot>`), or a primary slot whose derived secondary
    /// `0x0020` slot is also invalidated up to the deletion's `created_at`.
    pub(super) fn filter_deleted_key_package_events<'a>(
        candidates: &'a [Event],
        deletion_events: &[Event],
    ) -> Vec<&'a Event> {
        let mut deleted_event_ids: BTreeSet<(String, String)> = BTreeSet::new();
        let mut deleted_slots_until: BTreeMap<(String, String), u64> = BTreeMap::new();

        for del in deletion_events {
            if del.kind != Kind::EventDeletion || del.verify().is_err() {
                continue;
            }
            let author = del.pubkey.to_hex().to_ascii_lowercase();
            let del_ts = del.created_at.as_secs();
            for tag in del.tags.iter() {
                let s = tag.as_slice();
                match s.first().map(String::as_str) {
                    Some("e") => {
                        if let Some(eid) = s.get(1) {
                            deleted_event_ids.insert((author.clone(), eid.to_ascii_lowercase()));
                        }
                    }
                    Some("a") => {
                        if let Some(coord) = s.get(1) {
                            let mut parts = coord.splitn(3, ':');
                            let kind_str = parts.next().unwrap_or_default();
                            let pk_str = parts.next().unwrap_or_default();
                            let slot = parts.next().unwrap_or_default();
                            if kind_str == KIND_KEY_PACKAGE.to_string()
                                && pk_str.eq_ignore_ascii_case(&author)
                                && !slot.is_empty()
                            {
                                let slot_norm = slot.to_string();
                                deleted_slots_until
                                    .entry((author.clone(), slot_norm.clone()))
                                    .and_modify(|prev| *prev = (*prev).max(del_ts))
                                    .or_insert(del_ts);
                                if let Ok(slot_bytes) = parse_hex_32("d-slot", &slot_norm) {
                                    for sec_suite in OPERATED_CIPHERSUITE_IDS
                                        .into_iter()
                                        .filter(|&id| id != CIPHERSUITE_CLASSICAL_0X0001)
                                    {
                                        let derived = derive_suite_slot_hex(&slot_bytes, sec_suite);
                                        deleted_slots_until
                                            .entry((author.clone(), derived))
                                            .and_modify(|prev| *prev = (*prev).max(del_ts))
                                            .or_insert(del_ts);
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        candidates
            .iter()
            .filter(|ev| {
                let author = ev.pubkey.to_hex().to_ascii_lowercase();
                if deleted_event_ids.contains(&(author.clone(), ev.id.to_hex())) {
                    return false;
                }
                let d_slot = ev.tags.iter().find_map(|t| {
                    let s = t.as_slice();
                    (s.first().map(String::as_str) == Some("d"))
                        .then(|| s.get(1).cloned())
                        .flatten()
                });
                if let Some(slot) = d_slot
                    && let Some(&del_ts) = deleted_slots_until.get(&(author, slot))
                    && ev.created_at.as_secs() <= del_ts
                {
                    return false;
                }
                true
            })
            .collect()
    }

    /// Deduplicate per `(author, d-slot)` and parse every surviving KeyPackage
    /// with verified MLS `Lifetime` (`not_before <= check_now < not_after`).
    pub(super) fn parse_valid_peer_candidates(
        candidates: &[Event],
        deletion_events: &[Event],
        now_secs: u64,
    ) -> (Vec<ParsedPeerKpCandidate>, usize, usize) {
        let surviving = Self::filter_deleted_key_package_events(candidates, deletion_events);
        let mut best_by_slot: BTreeMap<(String, String), &Event> = BTreeMap::new();
        for ev in surviving {
            let k = ev.kind.as_u16();
            if k != KIND_KEY_PACKAGE && k != KIND_LEGACY_KEY_PACKAGE {
                continue;
            }
            if ev.verify().is_err() {
                continue;
            }
            let author = ev.pubkey.to_hex();
            let d_slot = ev
                .tags
                .iter()
                .find_map(|t| {
                    let s = t.as_slice();
                    if s.first().map(String::as_str) == Some("d") {
                        s.get(1).cloned()
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| ev.id.to_hex());
            let key = (author, d_slot);
            let replace = match best_by_slot.get(&key) {
                None => true,
                Some(prev) => {
                    ev.created_at > prev.created_at
                        || (ev.created_at == prev.created_at && ev.id < prev.id)
                }
            };
            if replace {
                best_by_slot.insert(key, ev);
            }
        }

        // OpenMLS stamps lifetimes with `SystemWallClock`, while tests may pass
        // a synthetic future timestamp to verify expiry; taking the max aligns both.
        let check_now = now_secs.max(SystemWallClock.now().0);
        let mut valid = Vec::new();
        let mut legacy_or_obsolete_count = 0usize;
        let mut incompatible_count = 0usize;

        for ((_, d_slot), ev) in best_by_slot {
            let bytes = match BASE64_STANDARD.decode(ev.content.trim().as_bytes()) {
                Ok(b) if !b.is_empty() => b,
                _ => match hex::decode(ev.content.trim()) {
                    Ok(b) if !b.is_empty() => b,
                    _ => {
                        incompatible_count += 1;
                        continue;
                    }
                },
            };
            let kp = KeyPackage::with_source_event_id(
                bytes,
                MessageId::new(ev.id.to_bytes().to_vec()),
            )
            .with_protocol_profile(ProtocolProfile::Current);
            let Ok(meta) = key_package_metadata(&kp) else {
                incompatible_count += 1;
                continue;
            };
            if ev.kind.as_u16() == KIND_LEGACY_KEY_PACKAGE
                || meta.protocol_profile != ProtocolProfile::Current
            {
                legacy_or_obsolete_count += 1;
                continue;
            }
            if !meta
                .credential_identity_hex
                .eq_ignore_ascii_case(&ev.pubkey.to_hex())
            {
                incompatible_count += 1;
                continue;
            }
            if check_now < meta.not_before || check_now >= meta.not_after {
                legacy_or_obsolete_count += 1;
                continue;
            }
            if !OPERATED_CIPHERSUITE_IDS.contains(&meta.ciphersuite) {
                incompatible_count += 1;
                continue;
            }
            valid.push((kp, meta, d_slot, ev.created_at.as_secs()));
        }

        (valid, legacy_or_obsolete_count, incompatible_count)
    }

    /// Map each valid KeyPackage to a logical device key that pairs a device's
    /// classical (`0x0001`) primary slot with its derived PQ (`0x0020`) slot so
    /// multi-device suite selection never drops a peer's classical-only device.
    ///
    /// Never group by `0x8011` `pq_pubkey`: ML-DSA-44 identity keys are
    /// account-wide (shared across every linked device via `kind 478`), so
    /// grouping by `pq_pubkey` collapses distinct sibling devices into one
    /// entry and can falsely select PQ `0x0020` when a sibling is classical-only.
    pub(super) fn assign_logical_device_keys(valid: &[ParsedPeerKpCandidate]) -> Vec<String> {
        let mut derived_to_primary: BTreeMap<(String, String), String> = BTreeMap::new();
        for (_, meta, d_slot, _) in valid {
            if meta.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001
                && let Ok(slot_bytes) = parse_hex_32("d-slot", d_slot)
            {
                let derived = derive_suite_slot_hex(&slot_bytes, CIPHERSUITE_PQ_0X0020);
                derived_to_primary.insert(
                    (meta.credential_identity_hex.to_ascii_lowercase(), derived),
                    d_slot.clone(),
                );
            }
        }
        valid
            .iter()
            .map(|(_, meta, d_slot, _)| {
                let author = meta.credential_identity_hex.to_ascii_lowercase();
                if let Some(primary) =
                    derived_to_primary.get(&(author.clone(), d_slot.clone()))
                {
                    format!("{author}:slot:{primary}")
                } else {
                    format!("{author}:slot:{d_slot}")
                }
            })
            .collect()
    }

    /// TLS-level inspection of a peer's KeyPackages for composer readiness UI.
    pub fn inspect_peer_key_packages(
        candidates: &[Event],
        deletion_events: &[Event],
        now_secs: u64,
    ) -> MarmotInspectedPeerKpSummary {
        let (valid, legacy_or_obsolete_count, incompatible_count) =
            Self::parse_valid_peer_candidates(candidates, deletion_events, now_secs);
        let device_keys = Self::assign_logical_device_keys(&valid);
        let mut all_devices: BTreeSet<String> = BTreeSet::new();
        let mut pq_devices: BTreeSet<String> = BTreeSet::new();
        let mut has_post_quantum = false;
        let mut has_classical = false;
        for ((_, meta, _, _), dev_key) in valid.iter().zip(device_keys) {
            all_devices.insert(dev_key.clone());
            if meta.ciphersuite == CIPHERSUITE_PQ_0X0020 {
                has_post_quantum = true;
                pq_devices.insert(dev_key);
            } else if meta.ciphersuite == CIPHERSUITE_CLASSICAL_0X0001 {
                has_classical = true;
            }
        }
        let all_devices_pq = !all_devices.is_empty() && all_devices.is_subset(&pq_devices);
        MarmotInspectedPeerKpSummary {
            valid_count: valid.len(),
            legacy_or_obsolete_count,
            incompatible_count,
            has_post_quantum,
            has_classical,
            device_count: all_devices.len(),
            all_devices_pq,
        }
    }

    pub(super) fn parse_peer_key_package_events(
        candidates: &[Event],
        deletion_events: &[Event],
        required_ciphersuite: Option<u16>,
        now_secs: u64,
    ) -> Result<Vec<KeyPackage>, String> {
        let (valid, _, _) =
            Self::parse_valid_peer_candidates(candidates, deletion_events, now_secs);
        let mut parsed: Vec<(KeyPackage, cgka_engine::KeyPackageMetadata, u64)> = valid
            .into_iter()
            .filter(|(_, meta, _, _)| {
                required_ciphersuite.is_none_or(|req_cs| meta.ciphersuite == req_cs)
            })
            .map(|(kp, meta, _, ts)| (kp, meta, ts))
            .collect();

        if parsed.is_empty() {
            return Err(match required_ciphersuite {
                Some(cs) => format!(
                    "no valid current-profile peer KeyPackages found for ciphersuite 0x{cs:04x}"
                ),
                None => "no valid current-profile peer KeyPackages found".to_string(),
            });
        }

        // Sort newest first and deduplicate by leaf_signature_key.
        parsed.sort_by_key(|a| std::cmp::Reverse(a.2));
        let mut seen_leaf_keys: BTreeSet<Vec<u8>> = BTreeSet::new();
        let mut out = Vec::new();
        for (kp, meta, _) in parsed {
            if seen_leaf_keys.insert(meta.leaf_signature_key) {
                out.push(kp);
            }
        }
        Ok(out)
    }

    pub(super) fn choose_founding_ciphersuite(
        requested: Option<u16>,
        candidates: &[Event],
        deletion_events: &[Event],
        now_secs: u64,
    ) -> Result<(u16, Vec<KeyPackage>), String> {
        if candidates.is_empty() {
            // Solo group uses requested suite or defaults to post-quantum 0x0020.
            return Ok((requested.unwrap_or(CIPHERSUITE_PQ_0X0020), Vec::new()));
        }

        // Device-preserving suite selection (matching MDK `pq_creator_selection`):
        // NEVER silently drop an invited peer or logical device whose KeyPackages
        // do not support the chosen ciphersuite.
        let (valid, _, _) =
            Self::parse_valid_peer_candidates(candidates, deletion_events, now_secs);
        if valid.is_empty() {
            return Err("no valid current-profile peer KeyPackages found".to_string());
        }
        let device_keys = Self::assign_logical_device_keys(&valid);
        let mut device_suites: BTreeMap<String, (String, BTreeSet<u16>)> = BTreeMap::new();
        for ((_, meta, _, _), dev_key) in valid.iter().zip(device_keys) {
            let entry = device_suites
                .entry(dev_key)
                .or_insert_with(|| (meta.credential_identity_hex.to_ascii_lowercase(), BTreeSet::new()));
            entry.1.insert(meta.ciphersuite);
        }

        let chosen_cs = select_founding_ciphersuite_for_devices(requested, &device_suites)?;
        let kps =
            Self::parse_peer_key_package_events(candidates, deletion_events, Some(chosen_cs), now_secs)?;
        Ok((chosen_cs, kps))
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_package_refresh_cadence_is_6_to_7_days_and_capped_at_not_after() {
        let now = 1_750_000_000u64;
        let not_after = now + 90 * 86_400;

        // Every sampled delay must fall strictly within [6d, 7d].
        for seed in [0u64, 1, 42, 86_400, 86_401, u64::MAX / 2, u64::MAX] {
            let delay = sample_key_package_refresh_delay_secs(seed);
            assert!(
                (KEY_PACKAGE_REFRESH_MIN_SECS..=KEY_PACKAGE_REFRESH_MAX_SECS).contains(&delay),
                "delay {delay} outside 6-7d bounds"
            );
            let refresh_at = compute_key_package_refresh_at(now, not_after, now, seed);
            assert!(refresh_at >= now + 6 * 86_400);
            assert!(refresh_at <= now + 7 * 86_400);
            // Must NOT wait until not_after - 7d (83d out)!
            assert!(refresh_at < not_after - 7 * 86_400);
        }

        // If not_after is sooner than 6d from publication, refresh_at caps at not_after.
        let short_not_after = now + 3 * 86_400;
        let capped = compute_key_package_refresh_at(now, short_not_after, now, 12345);
        assert_eq!(capped, short_not_after);
    }

    #[test]
    fn consumed_key_package_replacement_jitter_is_5_to_25_secs() {
        let mut saw_min = false;
        let mut saw_max = false;
        for seed in 0..100u64 {
            let jitter = sample_consumed_replacement_jitter_secs(seed);
            assert!(
                (KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MIN_SECS
                    ..=KEY_PACKAGE_CONSUMED_REPLACEMENT_JITTER_MAX_SECS)
                    .contains(&jitter),
                "consumed KP jitter {jitter} outside 5..=25s"
            );
            if jitter == 5 {
                saw_min = true;
            }
            if jitter == 25 {
                saw_max = true;
            }
        }
        assert!(saw_min && saw_max, "jitter range must cover full 5..=25s span");
    }

    #[test]
    fn key_package_future_clock_skew_capped_at_5_minutes() {
        let now = 1_750_000_000u64;
        // Within +5 min tolerance: preserved.
        assert_eq!(clamp_future_kp_timestamp(now + 120, now), now + 120);
        assert_eq!(clamp_future_kp_timestamp(now + 300, now), now + 300);
        // Beyond +5 min: clamped to now + 300.
        assert_eq!(clamp_future_kp_timestamp(now + 99_999, now), now + 300);

        // Future-skewed publication time cannot push refresh_at far into the future.
        let not_after = now + 90 * 86_400;
        let refresh = compute_key_package_refresh_at(now + 30 * 86_400, not_after, now, 0);
        assert_eq!(refresh, now + KEY_PACKAGE_MAX_FUTURE_SKEW_SECS + KEY_PACKAGE_REFRESH_MIN_SECS);
    }

    #[test]
    fn retained_private_material_grace_is_24h_min_not_after() {
        let replaced_at = 1_750_000_000u64;
        // Long-lived package: hard-deleted exactly 24h after replacement.
        let delete_long = retained_material_delete_at(replaced_at, replaced_at + 30 * 86_400);
        assert_eq!(delete_long, replaced_at + 86_400);

        // Near-expiry package: hard-deleted at not_after if earlier than 24h.
        let soon_expiry = replaced_at + 3_600;
        let delete_soon = retained_material_delete_at(replaced_at, soon_expiry);
        assert_eq!(delete_soon, soon_expiry);

        // Matches MDK `RetainedKeyPackagePrivateMaterial::delete_at()` identically.
        let kp = KeyPackage::new(vec![1, 2, 3]);
        let retained = RetainedKeyPackagePrivateMaterial {
            key_package: kp,
            key_package_ref: vec![0xaa; 32],
            not_after: MdkTimestamp(replaced_at + 30 * 86_400),
            replaced_at: MdkTimestamp(replaced_at),
            consumed: false,
            authored_event_id: None,
            awaiting_confirmed_replacement: false,
        };
        assert_eq!(retained.delete_at().0, delete_long);
    }

    #[test]
    fn shared_account_pq_pubkey_never_collapses_distinct_peer_devices() {
        let author = "11".repeat(32);
        let shared_pq_pk = vec![0x77u8; 32];
        let dev_a_slot_bytes = [0xaau8; 32];
        let dev_a_primary = hex::encode(dev_a_slot_bytes);
        let dev_a_pq = derive_suite_slot_hex(&dev_a_slot_bytes, CIPHERSUITE_PQ_0X0020);
        let dev_b_primary = hex::encode([0xbbu8; 32]);

        let make_meta = |ciphersuite: u16, leaf_byte: u8| cgka_engine::KeyPackageMetadata {
            key_package_ref_hex: hex::encode([leaf_byte; 32]),
            credential_identity_hex: author.clone(),
            protocol_profile: ProtocolProfile::Current,
            not_before: 0,
            not_after: 9_999_999_999,
            ciphersuite,
            advertised_ciphersuites: vec![ciphersuite],
            mls_extensions: Vec::new(),
            mls_proposals: Vec::new(),
            app_components: Vec::new(),
            leaf_signature_key: vec![leaf_byte; 32],
            last_resort: false,
            welcome_wrap_key: None,
            pq_pubkey: Some(shared_pq_pk.clone()),
            push_v2_advertised: false,
        };

        // Device A has both classical + derived PQ slots; Device B is classical-only;
        // both carry the same account-wide `0x8011` `pq_pubkey`.
        let valid: Vec<ParsedPeerKpCandidate> = vec![
            (
                KeyPackage::new(vec![1]),
                make_meta(CIPHERSUITE_CLASSICAL_0X0001, 1),
                dev_a_primary.clone(),
                100,
            ),
            (
                KeyPackage::new(vec![2]),
                make_meta(CIPHERSUITE_PQ_0X0020, 2),
                dev_a_pq,
                100,
            ),
            (
                KeyPackage::new(vec![3]),
                make_meta(CIPHERSUITE_CLASSICAL_0X0001, 3),
                dev_b_primary.clone(),
                100,
            ),
        ];

        let keys = MdkAccountSession::assign_logical_device_keys(&valid);
        assert_eq!(keys.len(), 3);
        // Device A's classical and derived PQ slot pair onto the SAME logical device.
        assert_eq!(keys[0], keys[1]);
        // Device B MUST remain a distinct logical device despite sharing `pq_pubkey`.
        assert_ne!(keys[0], keys[2]);
        assert!(keys[0].ends_with(&dev_a_primary));
        assert!(keys[2].ends_with(&dev_b_primary));
    }
}
