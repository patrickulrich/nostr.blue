//! BFT guardian failover/fanout transport, quorum info/checkstate, roots, subtrees, and sync (`P3-2`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use scruple_cash_core::{
    CheckStateRequest, CheckStateResponse, FederationInfo, Hash32,
    MerklePath, MerkleRootResponse, MerkleSubtreeResponse, Network,
    NullifierState, TreeState, MAX_CHECKSTATE_BATCH,
};
use serde::de::DeserializeOwned;
use serde::Serialize;

use super::attest::{
    federation_info_quorum_digest_with_trees, verify_and_extract_subtree_path,
    verify_federation_info, verify_merkle_root_response,
};
use super::engine::*;
use super::state::{
    EcashNoteState,
    FederationRecord, OutgoingTokenStatus,
};
use crate::error::{ScrupleError, ScrupleResult};
use crate::traits::{
    ScrupleClock, ScrupleStorage, ScrupleTransport,
    StarkProverBackend,
};

impl<T, S, P, C> ScrupleEcashEngine<T, S, P, C>
where
    T: ScrupleTransport,
    S: ScrupleStorage,
    P: StarkProverBackend,
    C: ScrupleClock,
{

    pub(crate) fn ordered_guardian_indices(&self, len: usize) -> Vec<usize> {
        if len == 0 {
            return Vec::new();
        }
        let start = self.guardian_cursor.load(Ordering::Relaxed) % len;
        (0..len).map(|offset| (start + offset) % len).collect()
    }

    pub(crate) fn advance_guardian_cursor(&self, len: usize) {
        if len > 1 {
            self.guardian_cursor.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub(crate) fn build_request_url(base_url: &str, path: &str, cors_proxy: Option<&str>) -> String {
        let target = format!("{}{path}", base_url.trim().trim_end_matches('/'));
        #[cfg(target_arch = "wasm32")]
        {
            match cors_proxy.map(str::trim).filter(|p| !p.is_empty()) {
                Some(proxy) => format!("{}/{}", proxy.trim_end_matches('/'), target),
                None => target,
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = cors_proxy;
            target
        }
    }

    pub(crate) async fn get_json_failover<R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        privacy: bool,
    ) -> ScrupleResult<R> {
        let eff_proxy = self.effective_cors_proxy(cors_proxy);
        let order = self.ordered_guardian_indices(urls.len());
        let mut last_err: Option<ScrupleError> = None;
        for (pos, idx) in order.into_iter().enumerate() {
            let base = &urls[idx];
            let url = Self::build_request_url(base, path, eff_proxy);
            let resp = if privacy {
                self.transport.privacy_get(&url).await
            } else {
                self.transport.get(&url).await
            };
            match resp {
                Ok(r) => match decode_gateway_response(r) {
                    Ok(v) => {
                        if pos > 0 {
                            self.guardian_cursor.store(idx, Ordering::Relaxed);
                        }
                        return Ok(v);
                    }
                    Err(e) if is_failover_error(&e) => {
                        self.advance_guardian_cursor(urls.len());
                        last_err = Some(e);
                    }
                    Err(e) => return Err(e),
                },
                Err(e) => {
                    self.advance_guardian_cursor(urls.len());
                    last_err = Some(ScrupleError::from(e));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| ScrupleError::Transport("no guardian URLs configured".into())))
    }

    pub(crate) async fn post_json_failover<Req: Serialize, R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        body: &Req,
        privacy: bool,
    ) -> ScrupleResult<R> {
        let body_json = serde_json::to_string(body)
            .map_err(|e| ScrupleError::InvalidArgument(format!("serialize request: {e}")))?;
        let eff_proxy = self.effective_cors_proxy(cors_proxy);
        let order = self.ordered_guardian_indices(urls.len());
        let mut last_err: Option<ScrupleError> = None;
        for (pos, idx) in order.into_iter().enumerate() {
            let base = &urls[idx];
            let url = Self::build_request_url(base, path, eff_proxy);
            let resp = if privacy {
                self.transport.privacy_post_json(&url, &body_json).await
            } else {
                self.transport.post_json(&url, &body_json).await
            };
            match resp {
                Ok(r) => match decode_gateway_response(r) {
                    Ok(v) => {
                        if pos > 0 {
                            self.guardian_cursor.store(idx, Ordering::Relaxed);
                        }
                        return Ok(v);
                    }
                    Err(e) if is_failover_error(&e) => {
                        self.advance_guardian_cursor(urls.len());
                        last_err = Some(e);
                    }
                    Err(e) => return Err(e),
                },
                Err(e) => {
                    self.advance_guardian_cursor(urls.len());
                    last_err = Some(ScrupleError::from(e));
                }
            }
        }
        Err(last_err.unwrap_or_else(|| ScrupleError::Transport("no guardian URLs configured".into())))
    }

    pub(crate) async fn get_json_fanout<R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        privacy: bool,
    ) -> Vec<(String, ScrupleResult<R>)> {
        let eff_proxy = self.effective_cors_proxy(cors_proxy);
        let futs = urls.iter().map(|base| {
            let base_owned = base.clone();
            let url = Self::build_request_url(base, path, eff_proxy);
            async move {
                let resp = if privacy {
                    self.transport.privacy_get(&url).await
                } else {
                    self.transport.get(&url).await
                };
                let res = match resp {
                    Ok(r) => decode_gateway_response(r),
                    Err(e) => Err(ScrupleError::from(e)),
                };
                (base_owned, res)
            }
        });
        futures::future::join_all(futs).await
    }

    pub(crate) async fn post_json_fanout<Req: Serialize, R: DeserializeOwned>(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        path: &str,
        body: &Req,
        privacy: bool,
    ) -> ScrupleResult<Vec<(String, ScrupleResult<R>)>> {
        let body_json = serde_json::to_string(body)
            .map_err(|e| ScrupleError::InvalidArgument(format!("serialize request: {e}")))?;
        let eff_proxy = self.effective_cors_proxy(cors_proxy);
        let futs = urls.iter().map(|base| {
            let base_owned = base.clone();
            let url = Self::build_request_url(base, path, eff_proxy);
            let payload = body_json.clone();
            async move {
                let resp = if privacy {
                    self.transport.privacy_post_json(&url, &payload).await
                } else {
                    self.transport.post_json(&url, &payload).await
                };
                let res = match resp {
                    Ok(r) => decode_gateway_response(r),
                    Err(e) => Err(ScrupleError::from(e)),
                };
                (base_owned, res)
            }
        });
        Ok(futures::future::join_all(futs).await)
    }

    /// Extract and validate canonical advertised guardian URLs from `FederationInfo`.
    /// Rejects duplicate or invalid guardian URLs in federated mode (`N > 1`, M-7).
    fn canonical_advertised_guardian_urls(
        info: &FederationInfo,
        allow_onion: bool,
        allow_loopback: bool,
    ) -> ScrupleResult<BTreeSet<String>> {
        let mut advertised = BTreeSet::new();
        for g in &info.custody.guardians {
            if g.url.trim().is_empty() {
                continue;
            }
            let Some(norm) = normalize_guardian_url_for(&g.url, allow_onion, allow_loopback) else {
                return Err(ScrupleError::InvalidFederation(format!(
                    "guardian {} advertised invalid URL '{}'",
                    g.guardian_id, g.url
                )));
            };
            if !advertised.insert(norm.clone()) && info.custody.guardians_total > 1 {
                return Err(ScrupleError::InvalidFederation(format!(
                    "duplicate canonical guardian URL '{norm}' in /v1/info"
                )));
            }
        }
        Ok(advertised)
    }

    /// Fetch `GET /v1/info` across all `urls`, requiring `>= M` distinct advertised guardians
    /// agreeing on `federation_info_quorum_digest` in federated mode (`N > 1`, M-7).
    ///
    /// Rolling-upgrade capabilities (`supported_lock_tags` and `htlc_preimage_disclosure`) are
    /// evaluated post-quorum via `>= M` distinct-voter threshold voting so rolling upgrades never
    /// split `/v1/info` quorum while preventing `< M` Byzantine guardians from spoofing support.
    pub(crate) async fn fetch_quorum_federation_info(
        &self,
        urls: &[String],
        cors_proxy: Option<&str>,
        expected_fed_id: Option<&Hash32>,
    ) -> ScrupleResult<FederationInfo> {
        let allow_loopback = self.state.network != Network::Mainnet || cfg!(test);
        let allow_onion = self.allow_onion_http || cfg!(test);
        let mut deduped_urls: Vec<String> = Vec::with_capacity(urls.len());
        let mut seen_input_urls: BTreeSet<String> = BTreeSet::new();
        for raw in urls {
            if let Some(norm) = normalize_guardian_url_for(raw, allow_onion, allow_loopback)
                && seen_input_urls.insert(norm.clone())
            {
                deduped_urls.push(norm);
            }
        }
        if deduped_urls.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "at least one valid guardian URL is required".into(),
            ));
        }

        if deduped_urls.len() <= 1 {
            let mut info: FederationInfo = self
                .get_json_failover(&deduped_urls, cors_proxy, "/v1/info", false)
                .await?;
            if info.network != self.state.network {
                return Err(ScrupleError::NetworkMismatch {
                    expected: self.state.network.to_string(),
                    actual: info.network.to_string(),
                });
            }
            if let Some(exp) = expected_fed_id
                && info.federation_id != *exp
            {
                return Err(ScrupleError::InvalidFederation(
                    "gateway returned mismatched federation_id".into(),
                ));
            }
            verify_federation_info(&info)?;
            if info.custody.guardians_total > 1 {
                return Err(ScrupleError::InvalidAttestation(format!(
                    "cannot verify {}-guardian federation /v1/info from a single guardian URL",
                    info.custody.guardians_total
                )));
            }
            let _ = Self::canonical_advertised_guardian_urls(&info, allow_onion, allow_loopback)?;
            info.supported_lock_tags = info.effective_supported_lock_tags();
            return Ok(info);
        }

        type SourcedVote = (String, FederationInfo, BTreeSet<String>);

        let results = self
            .get_json_fanout::<FederationInfo>(&deduped_urls, cors_proxy, "/v1/info", false)
            .await;
        let mut sourced_votes: Vec<SourcedVote> = Vec::new();
        let mut seen_sources: BTreeSet<String> = BTreeSet::new();
        let mut last_err: Option<ScrupleError> = None;

        for (raw_source, res) in results {
            let Some(canonical_source) =
                normalize_guardian_url_for(&raw_source, allow_onion, allow_loopback)
            else {
                last_err = Some(ScrupleError::InvalidArgument(format!(
                    "invalid guardian source URL '{raw_source}'"
                )));
                continue;
            };
            if !seen_sources.insert(canonical_source.clone()) {
                continue;
            }
            match res {
                Ok(info) => {
                    if info.network != self.state.network {
                        last_err = Some(ScrupleError::NetworkMismatch {
                            expected: self.state.network.to_string(),
                            actual: info.network.to_string(),
                        });
                        continue;
                    }
                    if let Some(exp) = expected_fed_id
                        && info.federation_id != *exp
                    {
                        last_err = Some(ScrupleError::InvalidFederation(
                            "gateway returned mismatched federation_id".into(),
                        ));
                        continue;
                    }
                    if let Err(e) = verify_federation_info(&info) {
                        last_err = Some(e);
                        continue;
                    }
                    let advertised = match Self::canonical_advertised_guardian_urls(
                        &info,
                        allow_onion,
                        allow_loopback,
                    ) {
                        Ok(set) => set,
                        Err(e) => {
                            last_err = Some(e);
                            continue;
                        }
                    };
                    if !advertised.is_empty() && !advertised.contains(&canonical_source) {
                        last_err = Some(ScrupleError::InvalidAttestation(format!(
                            "/v1/info source '{canonical_source}' is not in federation's advertised guardian URLs"
                        )));
                        continue;
                    }
                    sourced_votes.push((canonical_source, info, advertised));
                }
                Err(e) => last_err = Some(e),
            }
        }

        if sourced_votes.is_empty() {
            return Err(last_err.unwrap_or_else(|| {
                ScrupleError::Transport(
                    "no advertised guardian returned a valid /v1/info response".into(),
                )
            }));
        }

        let eligible_vote_count = |group: &[&SourcedVote]| -> usize {
            let Some(first) = group.first() else {
                return 0;
            };
            let max_votes = first.1.custody.guardians.len().max(1);
            let mut distinct_voters: BTreeSet<&str> = BTreeSet::new();
            for (src, _, advertised) in group {
                if advertised.is_empty() || advertised.contains(src.as_str()) {
                    distinct_voters.insert(src.as_str());
                }
            }
            distinct_voters.len().min(max_votes)
        };

        let apply_quorum_capabilities =
            |chosen: &mut FederationInfo, group: &[&SourcedVote], required: usize| {
                let mut candidate_tags: BTreeSet<u8> = BTreeSet::new();
                for (_, info, _) in group {
                    for tag in info.effective_supported_lock_tags() {
                        candidate_tags.insert(tag);
                    }
                }
                let mut agreed_tags: Vec<u8> = Vec::new();
                for tag in candidate_tags {
                    let voters: Vec<&SourcedVote> = group
                        .iter()
                        .copied()
                        .filter(|(_, info, _)| info.supports_lock_tag(tag))
                        .collect();
                    if eligible_vote_count(&voters) >= required {
                        agreed_tags.push(tag);
                    }
                }
                let disclosure_voters: Vec<&SourcedVote> = group
                    .iter()
                    .copied()
                    .filter(|(_, info, _)| info.htlc_preimage_disclosure)
                    .collect();
                chosen.supported_lock_tags = agreed_tags;
                chosen.htlc_preimage_disclosure =
                    eligible_vote_count(&disclosure_voters) >= required;
            };

        // 1. Exact full-quorum agreement on all security-critical fields including trees.
        let mut by_digest: BTreeMap<Hash32, Vec<&SourcedVote>> = BTreeMap::new();
        for vote in &sourced_votes {
            let digest = federation_info_quorum_digest_with_trees(&vote.1, true);
            by_digest.entry(digest).or_default().push(vote);
        }

        let mut best_count = 0usize;
        let mut best_required = 1usize;
        if let Some((count, group)) = by_digest
            .into_values()
            .map(|g| (eligible_vote_count(&g), g))
            .max_by_key(|(c, _)| *c)
        {
            let required = if group[0].1.custody.guardians_total > 1 {
                usize::from(group[0].1.custody.threshold).max(1)
            } else {
                1
            };
            best_count = count;
            best_required = required;
            if count >= required {
                let mut chosen = group
                    .iter()
                    .max_by_key(|(_, info, _)| info.epoch_id)
                    .map(|(_, info, _)| info.clone())
                    .unwrap_or_else(|| group[0].1.clone());
                apply_quorum_capabilities(&mut chosen, &group, required);
                return Ok(chosen);
            }
        }

        // 2. Mid-tree-rotation fallback: require `>= M` distinct advertised guardians agreeing
        //    on all non-tree custody/vault/fee/limit policy fields, then within that policy
        //    quorum require `>= f + 1` (`N - M + 1`) distinct advertised guardians agreeing on
        //    the exact `(active_tree_id, retired_trees)` state (breaking ties by highest
        //    `(active_tree_id, epoch_id)`) so up to `f` Byzantine guardians cannot hijack tree
        //    rotation with an arbitrarily high `active_tree_id`.
        let mut by_policy: BTreeMap<Hash32, Vec<&SourcedVote>> = BTreeMap::new();
        for vote in &sourced_votes {
            let pd = federation_info_quorum_digest_with_trees(&vote.1, false);
            by_policy.entry(pd).or_default().push(vote);
        }
        if let Some((policy_count, policy_group)) = by_policy
            .into_values()
            .map(|g| (eligible_vote_count(&g), g))
            .max_by_key(|(c, _)| *c)
        {
            let required = if policy_group[0].1.custody.guardians_total > 1 {
                usize::from(policy_group[0].1.custody.threshold).max(1)
            } else {
                1
            };
            if policy_count >= required {
                let min_tree_support = if policy_group[0].1.custody.guardians_total > 1 {
                    usize::from(
                        policy_group[0]
                            .1
                            .custody
                            .guardians_total
                            .saturating_sub(policy_group[0].1.custody.threshold)
                            .saturating_add(1),
                    )
                    .max(1)
                } else {
                    1
                };
                let mut by_tree_state: BTreeMap<Hash32, Vec<&SourcedVote>> = BTreeMap::new();
                for &vote in &policy_group {
                    let td = federation_info_quorum_digest_with_trees(&vote.1, true);
                    by_tree_state.entry(td).or_default().push(vote);
                }
                if let Some((tcount, _, _, tgroup)) = by_tree_state
                    .into_values()
                    .map(|tg| {
                        let tc = eligible_vote_count(&tg);
                        let active_tid = tg[0].1.trees.active_tree_id;
                        let max_ep = tg.iter().map(|(_, i, _)| i.epoch_id).max().unwrap_or(0);
                        (tc, active_tid, max_ep, tg)
                    })
                    .max_by_key(|(tc, active_tid, max_ep, _)| (*tc, *active_tid, *max_ep))
                    && tcount >= min_tree_support
                {
                    let mut chosen = tgroup
                        .iter()
                        .max_by_key(|(_, info, _)| info.epoch_id)
                        .map(|(_, info, _)| info.clone())
                        .unwrap_or_else(|| tgroup[0].1.clone());
                    apply_quorum_capabilities(&mut chosen, &policy_group, required);
                    return Ok(chosen);
                }
                return Err(ScrupleError::InvalidAttestation(format!(
                    "/v1/info mid-rotation tree disagreement: no tree state reached required support >= {min_tree_support}"
                )));
            }
        }

        Err(ScrupleError::InvalidAttestation(format!(
            "/v1/info quorum disagreement: highest matching count {best_count} < threshold {best_required}"
        )))
    }

    /// Fetch `/v1/merkle/root/{tree_id}` with BFT quorum fanout (`>= N - M + 1` verified responses
    /// in federated mode) and bounded Epoch-0 bootstrap retries, returning the highest verified
    /// `(epoch_id, epoch_timestamp)` attestation.
    pub(crate) async fn fetch_verified_root(
        &self,
        info: &FederationInfo,
        urls: &[String],
        cors_proxy: Option<&str>,
        tree_id: u32,
        min_epoch_id: Option<u64>,
        min_epoch_ts: Option<u64>,
    ) -> ScrupleResult<MerkleRootResponse> {
        const MAX_ROOT_ATTEMPTS: usize = 5;
        let path = format!("/v1/merkle/root/{tree_id}");
        let require_active = tree_id == info.trees.active_tree_id;
        let threshold = usize::from(info.custody.threshold).max(1);
        let min_honest = if info.custody.guardians_total > 1 && urls.len() > 1 {
            usize::from(
                info.custody
                    .guardians_total
                    .saturating_sub(info.custody.threshold)
                    .saturating_add(1),
            )
            .min(urls.len())
            .max(1)
        } else {
            1
        };

        let mut last_err: Option<ScrupleError> = None;
        for _attempt in 0..MAX_ROOT_ATTEMPTS {
            if urls.len() <= 1 {
                match self
                    .get_json_failover::<MerkleRootResponse>(urls, cors_proxy, &path, false)
                    .await
                {
                    Ok(r) => {
                        match verify_merkle_root_response(
                            info,
                            &r,
                            Some(tree_id),
                            require_active,
                            min_epoch_id,
                            min_epoch_ts,
                        ) {
                            Ok(()) => return Ok(r),
                            Err(e) => last_err = Some(e),
                        }
                    }
                    Err(e) => last_err = Some(e),
                }
                continue;
            }

            let results = self
                .get_json_fanout::<MerkleRootResponse>(urls, cors_proxy, &path, false)
                .await;
            let mut verified: Vec<MerkleRootResponse> = Vec::new();
            let mut non_active_count = 0usize;
            for (_u, res) in results {
                match res {
                    Ok(r) => {
                        if require_active && r.tree_id == tree_id && r.state != TreeState::Active {
                            non_active_count += 1;
                        }
                        match verify_merkle_root_response(
                            info,
                            &r,
                            Some(tree_id),
                            require_active,
                            min_epoch_id,
                            min_epoch_ts,
                        ) {
                            Ok(()) => verified.push(r),
                            Err(e) => last_err = Some(e),
                        }
                    }
                    Err(e) => last_err = Some(e),
                }
            }
            if verified.len() >= min_honest {
                verified.sort_by_key(|r| (r.epoch_id, r.epoch_timestamp));
                if let Some(best) = verified.pop() {
                    // Epoch-0 cold-start probe (`P1-5`): if all guardians are still at epoch 0,
                    // probe sequentially starting at `idx = 1 % N` so only ONE lazy `AdvanceClock`
                    // BFT round is triggered rather than flooding all N guardians simultaneously.
                    if best.epoch_id == 0 && urls.len() > 1 {
                        let probe_idx = 1 % urls.len();
                        let eff_proxy = self.effective_cors_proxy(cors_proxy);
                        let probe_url = Self::build_request_url(&urls[probe_idx], &path, eff_proxy);
                        if let Ok(resp) = self.transport.get(&probe_url).await
                            && let Ok(r) = decode_gateway_response::<MerkleRootResponse>(resp)
                            && verify_merkle_root_response(
                                info,
                                &r,
                                Some(tree_id),
                                require_active,
                                min_epoch_id,
                                min_epoch_ts,
                            )
                            .is_ok()
                            && r.epoch_id > 0
                        {
                            return Ok(r);
                        }
                    }
                    return Ok(best);
                }
            }
            // Bail early when >= M guardians already report the active tree rotated to Retired/Pruned.
            if require_active && non_active_count >= threshold {
                break;
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidAttestation(format!(
                "failed to reach {min_honest}-guardian verified root quorum for tree {tree_id}"
            ))
        }))
    }

    /// Fetch live federation proof-of-reserves JSON (`GET /v1/reserves`) for wallet inspection.
    pub async fn get_federation_reserves(&self, fed_id: &Hash32) -> ScrupleResult<serde_json::Value> {
        let rec = self.federation_rec(fed_id)?;
        self.get_json_failover(
            &rec.guardian_urls,
            rec.cors_proxy_url.as_deref(),
            "/v1/reserves",
            false,
        )
        .await
    }

    /// Join a SIP-0002 federation from one or more bootstrap guardian URLs,
    /// validating `3M > 2N` BFT quorum safety, `federation_id`, network match,
    /// multi-guardian `/v1/info` agreement, and ML-DSA-65 active Merkle root attestation.
    pub async fn join_federation(
        &mut self,
        bootstrap_urls: &[String],
        cors_proxy_url: Option<String>,
    ) -> ScrupleResult<FederationInfo> {
        self.join_federation_pinned(bootstrap_urls, cors_proxy_url, None)
            .await
    }

    /// Join a SIP-0002 federation with optional `expected_fed_id` pinning (`SCR-10`).
    ///
    /// When `expected_fed_id` is `Some(exp)`, verifies the derived `federation_id` matches `*exp`
    /// BEFORE mutating in-memory wallet state or persisting to the encrypted vault, trying every
    /// supplied bootstrap guardian URL in order.
    pub async fn join_federation_pinned(
        &mut self,
        bootstrap_urls: &[String],
        cors_proxy_url: Option<String>,
        expected_fed_id: Option<&Hash32>,
    ) -> ScrupleResult<FederationInfo> {
        let allow_loopback = self.state.network != Network::Mainnet || cfg!(test);
        let allow_onion = self.allow_onion_http || cfg!(test);
        let mut cleaned_bootstrap: Vec<String> = Vec::new();
        for u in bootstrap_urls {
            if let Some(norm) = normalize_guardian_url_for(u, allow_onion, allow_loopback)
                && !cleaned_bootstrap.contains(&norm)
            {
                cleaned_bootstrap.push(norm);
            }
        }
        if cleaned_bootstrap.is_empty() {
            return Err(ScrupleError::InvalidArgument(
                "at least one valid HTTPS guardian URL is required".into(),
            ));
        }
        let proxy_clean = match cors_proxy_url
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
        {
            Some(raw) => Some(self.validate_cors_proxy_url(&raw)?),
            None => None,
        };

        let eff_proxy = self.effective_cors_proxy(proxy_clean.as_deref());
        let mut bootstrap_info: Option<FederationInfo> = None;
        let mut last_err: Option<ScrupleError> = None;
        for base in &cleaned_bootstrap {
            let url = Self::build_request_url(base, "/v1/info", eff_proxy);
            let resp = match self.transport.get(&url).await {
                Ok(r) => r,
                Err(e) => {
                    last_err = Some(ScrupleError::from(e));
                    continue;
                }
            };
            let candidate: FederationInfo = match decode_gateway_response(resp) {
                Ok(v) => v,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };
            if candidate.network != self.state.network {
                last_err = Some(ScrupleError::NetworkMismatch {
                    expected: self.state.network.to_string(),
                    actual: candidate.network.to_string(),
                });
                continue;
            }
            if let Err(e) = verify_federation_info(&candidate) {
                last_err = Some(e);
                continue;
            }
            if let Some(exp) = expected_fed_id
                && candidate.federation_id != *exp
            {
                last_err = Some(ScrupleError::InvalidFederation(format!(
                    "gateway returned mismatched federation_id {} (expected {})",
                    hex::encode(candidate.federation_id),
                    hex::encode(exp)
                )));
                continue;
            }
            bootstrap_info = Some(candidate);
            break;
        }
        let bootstrap_info = bootstrap_info.ok_or_else(|| {
            last_err.unwrap_or_else(|| {
                ScrupleError::Transport(
                    "no bootstrap guardian returned a valid /v1/info response".into(),
                )
            })
        })?;

        let urls = resolve_guardian_urls(&bootstrap_info, &cleaned_bootstrap, allow_onion, allow_loopback)?;
        let pinned_fed_id = expected_fed_id.copied().unwrap_or(bootstrap_info.federation_id);

        // In federated mode (N > 1), fan out `/v1/info` across all resolved guardians and
        // require `>= M` matching quorum digests before trusting fees/limits/custody.
        let mut info = if urls.len() > 1 {
            self.fetch_quorum_federation_info(
                &urls,
                proxy_clean.as_deref(),
                Some(&pinned_fed_id),
            )
            .await?
        } else {
            if bootstrap_info.custody.guardians_total > 1 {
                return Err(ScrupleError::InvalidAttestation(format!(
                    "cannot join {}-guardian federation from a single guardian URL",
                    bootstrap_info.custody.guardians_total
                )));
            }
            let mut single = bootstrap_info;
            single.supported_lock_tags = single.effective_supported_lock_tags();
            single
        };
        if let Some(exp) = expected_fed_id
            && info.federation_id != *exp
        {
            return Err(ScrupleError::InvalidFederation(format!(
                "joined federation_id {} did not match expected {}",
                hex::encode(info.federation_id),
                hex::encode(exp)
            )));
        }

        let root_resp = self
            .fetch_verified_root(&info, &urls, proxy_clean.as_deref(), info.trees.active_tree_id, None, None)
            .await?;

        let fed_key = hex::encode(info.federation_id);
        let (existing_cap, existing_subtrees, prev_epoch_id, prev_epoch_ts) = self
            .state
            .federations
            .get(&fed_key)
            .map(|r| {
                (
                    Some(r.soft_balance_cap_grains),
                    r.cached_subtrees.clone(),
                    r.last_attested_epoch_id,
                    r.last_attested_epoch_timestamp,
                )
            })
            .unwrap_or((None, BTreeMap::new(), 0, 0));

        if root_resp.epoch_id < prev_epoch_id || root_resp.epoch_timestamp < prev_epoch_ts {
            return Err(ScrupleError::InvalidAttestation(
                "attested Merkle root epoch regressed on join".into(),
            ));
        }

        info.epoch_id = root_resp.epoch_id;
        info.epoch_timestamp = root_resp.epoch_timestamp;

        self.state.federations.insert(
            fed_key,
            FederationRecord {
                info: info.clone(),
                guardian_urls: urls,
                cors_proxy_url: proxy_clean,
                soft_balance_cap_grains: existing_cap
                    .unwrap_or(self.state.default_soft_balance_cap_grains),
                cached_subtrees: existing_subtrees,
                last_attested_epoch_id: root_resp.epoch_id,
                last_attested_epoch_timestamp: root_resp.epoch_timestamp,
            },
        );
        self.save().await?;
        Ok(info)
    }

    /// Refresh `/v1/info` (with BFT quorum agreement) and ML-DSA-65 attested active Merkle root for `fed_id`.
    /// Skips encrypted vault persistence when federation metadata and attested epoch are unchanged.
    pub async fn sync_federation(
        &mut self,
        fed_id: &Hash32,
    ) -> ScrupleResult<(FederationInfo, MerkleRootResponse)> {
        let rec = self.federation_rec(fed_id)?.clone();
        let allow_loopback = self.state.network != Network::Mainnet || cfg!(test);
        let allow_onion = self.allow_onion_http || cfg!(test);
        let mut info = self
            .fetch_quorum_federation_info(
                &rec.guardian_urls,
                rec.cors_proxy_url.as_deref(),
                Some(fed_id),
            )
            .await?;

        // Refresh canonical guardian URLs when quorum-agreed guardian descriptors update.
        // Fail closed (M-7) if the synced descriptor set contains duplicate/aliased or insufficient URLs.
        let updated_urls =
            resolve_guardian_urls(&info, &rec.guardian_urls, allow_onion, allow_loopback)?;

        let root_resp = self
            .fetch_verified_root(
                &info,
                &updated_urls,
                rec.cors_proxy_url.as_deref(),
                info.trees.active_tree_id,
                Some(rec.last_attested_epoch_id),
                Some(rec.last_attested_epoch_timestamp),
            )
            .await?;

        info.epoch_id = root_resp.epoch_id;
        info.epoch_timestamp = root_resp.epoch_timestamp;

        let changed = rec.last_attested_epoch_id != root_resp.epoch_id
            || rec.last_attested_epoch_timestamp != root_resp.epoch_timestamp
            || rec.guardian_urls != updated_urls
            || rec.info.trees.active_tree_id != info.trees.active_tree_id
            || rec.info.trees.retired_trees.len() != info.trees.retired_trees.len()
            || rec.info.status != info.status
            || rec.info.fees.swap_fee_grains != info.fees.swap_fee_grains
            || rec.info.effective_supported_lock_tags() != info.effective_supported_lock_tags()
            || rec.info.htlc_preimage_disclosure != info.htlc_preimage_disclosure;

        let target = self.federation_rec_mut(fed_id)?;
        target.info = info.clone();
        target.guardian_urls = updated_urls;
        target.last_attested_epoch_id = root_resp.epoch_id;
        target.last_attested_epoch_timestamp = root_resp.epoch_timestamp;
        if changed {
            self.save().await?;
        }
        Ok((info, root_resp))
    }

    /// Parallel 1-RTT federation + note-state sync (`P1-5`): overlaps quorum `/v1/info` and
    /// `/v1/merkle/root` with padded `/v1/checkstate` via `futures::join!`, persisting once
    /// only if state actually changed.
    pub async fn sync_federation_and_notes(
        &mut self,
        fed_id: &Hash32,
    ) -> ScrupleResult<(FederationInfo, MerkleRootResponse, usize)> {
        let rec = self.federation_rec(fed_id)?.clone();
        let allow_loopback = self.state.network != Network::Mainnet || cfg!(test);
        let allow_onion = self.allow_onion_http || cfg!(test);
        let sync_epoch_bucket = Some(rec.last_attested_epoch_id / 64);

        let mut notes_by_tree: BTreeMap<u32, Vec<(usize, Hash32)>> = BTreeMap::new();
        for (idx, n) in self.state.notes.iter().enumerate() {
            if n.fed_id == *fed_id && n.state == EcashNoteState::Unspent {
                notes_by_tree.entry(n.tree_id).or_default().push((idx, n.nullifier()?));
            }
        }
        let mut outgoing_by_tree: BTreeMap<u32, Vec<(usize, Hash32)>> = BTreeMap::new();
        for (idx, tok) in self.state.outgoing_tokens.iter().enumerate() {
            if tok.fed_id == *fed_id
                && tok.status == OutgoingTokenStatus::Unclaimed
                && let Some(nf_hex) = tok.nullifiers_hex.first()
                && let Ok(bytes) = hex::decode(nf_hex)
                && let Ok(nf) = <[u8; 32]>::try_from(bytes)
            {
                outgoing_by_tree.entry(tok.tree_id).or_default().push((idx, nf));
            }
        }

        let fed_fut = async {
            let mut info = self
                .fetch_quorum_federation_info(
                    &rec.guardian_urls,
                    rec.cors_proxy_url.as_deref(),
                    Some(fed_id),
                )
                .await?;
            let updated_urls =
                resolve_guardian_urls(&info, &rec.guardian_urls, allow_onion, allow_loopback)?;
            let root_resp = self
                .fetch_verified_root(
                    &info,
                    &updated_urls,
                    rec.cors_proxy_url.as_deref(),
                    info.trees.active_tree_id,
                    Some(rec.last_attested_epoch_id),
                    Some(rec.last_attested_epoch_timestamp),
                )
                .await?;
            info.epoch_id = root_resp.epoch_id;
            info.epoch_timestamp = root_resp.epoch_timestamp;
            Ok::<_, ScrupleError>((info, updated_urls, root_resp))
        };

        let notes_fut = async {
            let mut note_updates: Vec<(usize, Option<NullifierState>)> = Vec::new();
            for (tree_id, items) in &notes_by_tree {
                let nfs: Vec<Hash32> = items.iter().map(|(_, nf)| *nf).collect();
                let states = self
                    .checkstate_quorum_agreed(fed_id, *tree_id, &nfs, sync_epoch_bucket)
                    .await?;
                for ((note_idx, _), st_opt) in items.iter().zip(states) {
                    note_updates.push((*note_idx, st_opt));
                }
            }
            let mut outgoing_updates: Vec<(usize, Option<NullifierState>)> = Vec::new();
            for (tree_id, items) in &outgoing_by_tree {
                let nfs: Vec<Hash32> = items.iter().map(|(_, nf)| *nf).collect();
                if let Ok(states) = self
                    .checkstate_quorum_agreed(fed_id, *tree_id, &nfs, sync_epoch_bucket)
                    .await
                {
                    for ((tok_idx, _), st_opt) in items.iter().zip(states) {
                        outgoing_updates.push((*tok_idx, st_opt));
                    }
                }
            }
            Ok::<_, ScrupleError>((note_updates, outgoing_updates))
        };

        let (fed_res, notes_res) = futures::join!(fed_fut, notes_fut);
        let (info, updated_urls, root_resp) = fed_res?;

        let mut dirty = rec.last_attested_epoch_id != root_resp.epoch_id
            || rec.last_attested_epoch_timestamp != root_resp.epoch_timestamp
            || rec.guardian_urls != updated_urls
            || rec.info.trees.active_tree_id != info.trees.active_tree_id
            || rec.info.trees.retired_trees.len() != info.trees.retired_trees.len()
            || rec.info.status != info.status
            || rec.info.fees.swap_fee_grains != info.fees.swap_fee_grains
            || rec.info.effective_supported_lock_tags() != info.effective_supported_lock_tags()
            || rec.info.htlc_preimage_disclosure != info.htlc_preimage_disclosure;

        let target = self.federation_rec_mut(fed_id)?;
        target.info = info.clone();
        target.guardian_urls = updated_urls;
        target.last_attested_epoch_id = root_resp.epoch_id;
        target.last_attested_epoch_timestamp = root_resp.epoch_timestamp;

        let mut marked_spent = 0usize;
        if let Ok((note_updates, outgoing_updates)) = notes_res {
            for (note_idx, st_opt) in note_updates {
                if matches!(st_opt, Some(NullifierState::Spent | NullifierState::Pruned))
                    && let Some(n) = self.state.notes.get_mut(note_idx)
                    && n.state == EcashNoteState::Unspent
                {
                    n.state = EcashNoteState::Spent;
                    marked_spent += 1;
                    dirty = true;
                }
            }
            let mut outgoing_changed = false;
            for (tok_idx, st_opt) in outgoing_updates {
                if matches!(st_opt, Some(NullifierState::Spent | NullifierState::Pruned))
                    && let Some(tok) = self.state.outgoing_tokens.get_mut(tok_idx)
                    && tok.status == OutgoingTokenStatus::Unclaimed
                {
                    tok.status = OutgoingTokenStatus::Claimed;
                    outgoing_changed = true;
                    dirty = true;
                }
            }
            if outgoing_changed {
                self.state.prune_outgoing_tokens();
            }
        }

        if dirty {
            self.save().await?;
        }
        Ok((info, root_resp, marked_spent))
    }

    /// Reconcile local `Unspent` note states via padded multiples-of-32 `/v1/checkstate`.
    pub async fn sync_note_states(&mut self, fed_id: &Hash32) -> ScrupleResult<usize> {
        let mut by_tree: BTreeMap<u32, Vec<(usize, Hash32)>> = BTreeMap::new();
        for (idx, n) in self.state.notes.iter().enumerate() {
            if n.fed_id == *fed_id && n.state == EcashNoteState::Unspent {
                by_tree.entry(n.tree_id).or_default().push((idx, n.nullifier()?));
            }
        }
        let sync_epoch_bucket = self
            .federation_rec(fed_id)
            .ok()
            .map(|r| r.last_attested_epoch_id / 64);
        let mut marked_spent = 0usize;
        for (tree_id, items) in by_tree {
            let nfs: Vec<Hash32> = items.iter().map(|(_, nf)| *nf).collect();
            let states = self
                .checkstate_quorum_agreed(fed_id, tree_id, &nfs, sync_epoch_bucket)
                .await?;
            for ((note_idx, _), st_opt) in items.into_iter().zip(states) {
                if matches!(st_opt, Some(NullifierState::Spent | NullifierState::Pruned)) {
                    self.state.notes[note_idx].state = EcashNoteState::Spent;
                    marked_spent += 1;
                }
            }
        }

        // Also check unclaimed outgoing bearer tokens so redeemed tokens automatically
        // transition `Unclaimed -> Claimed`.
        let mut outgoing_by_tree: BTreeMap<u32, Vec<(usize, Hash32)>> = BTreeMap::new();
        for (idx, tok) in self.state.outgoing_tokens.iter().enumerate() {
            if tok.fed_id == *fed_id
                && tok.status == OutgoingTokenStatus::Unclaimed
                && let Some(nf_hex) = tok.nullifiers_hex.first()
                && let Ok(bytes) = hex::decode(nf_hex)
                && let Ok(nf) = <[u8; 32]>::try_from(bytes)
            {
                outgoing_by_tree.entry(tok.tree_id).or_default().push((idx, nf));
            }
        }
        let mut outgoing_updated = false;
        for (tree_id, items) in outgoing_by_tree {
            let nfs: Vec<Hash32> = items.iter().map(|(_, nf)| *nf).collect();
            if let Ok(states) = self
                .checkstate_quorum_agreed(fed_id, tree_id, &nfs, sync_epoch_bucket)
                .await
            {
                for ((tok_idx, _), st_opt) in items.into_iter().zip(states) {
                    if matches!(st_opt, Some(NullifierState::Spent | NullifierState::Pruned)) {
                        self.state.outgoing_tokens[tok_idx].status = OutgoingTokenStatus::Claimed;
                        outgoing_updated = true;
                    }
                }
            }
        }
        if outgoing_updated {
            self.state.prune_outgoing_tokens();
        }

        if marked_spent > 0 || outgoing_updated {
            self.save().await?;
        }
        Ok(marked_spent)
    }

    /// Multi-guardian BFT `/v1/checkstate` returning `Some(state)` ONLY when `>= M` distinct
    /// guardians agree on that exact state (grouping `Spent | Pruned` together as `Spent`),
    /// and `None` when quorum agreement is not reached (failing closed).
    ///
    /// Privacy defense against 2-guardian intersection: generates ONE shared padded decoy set
    /// per fanout chunk and independently shuffles it per guardian so `Set(G_i) ∩ Set(G_j)`
    /// equals the entire padded batch instead of isolating real nullifiers.
    pub(crate) async fn checkstate_quorum_agreed(
        &self,
        fed_id: &Hash32,
        tree_id: u32,
        real_nullifiers: &[Hash32],
        deterministic_sync_bucket: Option<u64>,
    ) -> ScrupleResult<Vec<Option<NullifierState>>> {
        if real_nullifiers.is_empty() {
            return Ok(Vec::new());
        }
        let rec = self.federation_rec(fed_id)?;
        let max_real = MAX_CHECKSTATE_BATCH - CHECKSTATE_PADDING_MULTIPLE;
        let mut out = Vec::with_capacity(real_nullifiers.len());
        let mut offset = 0usize;
        let mut chunk_idx = 0u32;

        while offset < real_nullifiers.len() {
            let end = (offset + max_real).min(real_nullifiers.len());
            let slice = &real_nullifiers[offset..end];
            let shared_pool = build_shared_checkstate_pool(
                slice,
                deterministic_sync_bucket.map(|b| (&*self.master_seed, fed_id, tree_id, b, chunk_idx)),
            );
            let padded_len = shared_pool.len();

            if rec.info.custody.guardians_total > 1 && rec.guardian_urls.len() > 1 {
                let eff_proxy = self.effective_cors_proxy(rec.cors_proxy_url.as_deref());
                let futs = rec.guardian_urls.iter().map(|base| {
                    let (padded, real_positions) = shuffle_checkstate_pool(&shared_pool, slice.len());
                    let url = Self::build_request_url(base, "/v1/checkstate", eff_proxy);
                    let req = CheckStateRequest {
                        tree_id,
                        nullifiers: padded,
                    };
                    async move {
                        let body_json = serde_json::to_string(&req)
                            .map_err(|e| ScrupleError::InvalidArgument(format!("serialize request: {e}")))?;
                        let resp = self.transport.privacy_post_json(&url, &body_json).await?;
                        let parsed: CheckStateResponse = decode_gateway_response(resp)?;
                        Ok::<_, ScrupleError>((parsed, real_positions))
                    }
                });
                let results = futures::future::join_all(futs).await;

                let mut per_guardian_real: Vec<Vec<NullifierState>> = Vec::new();
                let mut last_err: Option<ScrupleError> = None;
                for res in results {
                    match res {
                        Ok((r, real_positions)) if r.states.len() == padded_len => {
                            let aligned: Vec<NullifierState> = real_positions
                                .into_iter()
                                .map(|pos| r.states[pos])
                                .collect();
                            per_guardian_real.push(aligned);
                        }
                        Ok((r, _)) => {
                            last_err = Some(ScrupleError::InvalidResponse(format!(
                                "checkstate returned {} states, expected {padded_len}",
                                r.states.len()
                            )));
                        }
                        Err(e) => last_err = Some(e),
                    }
                }
                let threshold = rec.info.custody.threshold as usize;
                if per_guardian_real.len() < threshold {
                    return Err(last_err.unwrap_or_else(|| {
                        ScrupleError::InvalidAttestation(format!(
                            "checkstate received {} valid guardian responses < threshold {threshold}",
                            per_guardian_real.len()
                        ))
                    }));
                }
                for local_i in 0..slice.len() {
                    let spent_votes = per_guardian_real
                        .iter()
                        .filter(|s| matches!(s[local_i], NullifierState::Spent | NullifierState::Pruned))
                        .count();
                    let pending_votes = per_guardian_real
                        .iter()
                        .filter(|s| matches!(s[local_i], NullifierState::Pending))
                        .count();
                    let unspent_votes = per_guardian_real
                        .iter()
                        .filter(|s| matches!(s[local_i], NullifierState::Unspent))
                        .count();
                    if spent_votes >= threshold {
                        out.push(Some(NullifierState::Spent));
                    } else if pending_votes >= threshold {
                        out.push(Some(NullifierState::Pending));
                    } else if unspent_votes >= threshold {
                        out.push(Some(NullifierState::Unspent));
                    } else {
                        out.push(None);
                    }
                }
            } else {
                let (padded, real_positions) = shuffle_checkstate_pool(&shared_pool, slice.len());
                let req = CheckStateRequest {
                    tree_id,
                    nullifiers: padded,
                };
                let resp: CheckStateResponse = self
                    .post_json_failover(
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        "/v1/checkstate",
                        &req,
                        true,
                    )
                    .await?;
                if resp.states.len() != padded_len {
                    return Err(ScrupleError::InvalidResponse(format!(
                        "checkstate returned {} states, expected {padded_len}",
                        resp.states.len()
                    )));
                }
                for pos in real_positions {
                    out.push(Some(resp.states[pos]));
                }
            }
            offset = end;
            chunk_idx = chunk_idx.saturating_add(1);
        }
        Ok(out)
    }

    pub(crate) async fn checkstate_padded(
        &self,
        fed_id: &Hash32,
        tree_id: u32,
        real_nullifiers: &[Hash32],
    ) -> ScrupleResult<Vec<NullifierState>> {
        let agreed = self
            .checkstate_quorum_agreed(fed_id, tree_id, real_nullifiers, None)
            .await?;
        let mut out = Vec::with_capacity(agreed.len());
        for st_opt in agreed {
            match st_opt {
                Some(st) => out.push(st),
                None => {
                    return Err(ScrupleError::InvalidAttestation(
                        "checkstate failed to reach >= M guardian quorum agreement".into(),
                    ));
                }
            }
        }
        Ok(out)
    }

    /// Fetch a verified ML-DSA-65 attested root from the first honest guardian in rotated order,
    /// verifying signatures *inside* the guardian failover loop so a Byzantine Guardian 0 cannot
    /// DoS root fetching by returning HTTP 200 with invalid signatures.
    pub(crate) async fn fetch_verified_root_failover(
        &self,
        info: &FederationInfo,
        urls: &[String],
        cors_proxy: Option<&str>,
        tree_id: u32,
        min_epoch_id: Option<u64>,
        min_epoch_ts: Option<u64>,
    ) -> ScrupleResult<MerkleRootResponse> {
        let path = format!("/v1/merkle/root/{tree_id}");
        let require_active = tree_id == info.trees.active_tree_id;
        let eff_proxy = self.effective_cors_proxy(cors_proxy);
        let order = self.ordered_guardian_indices(urls.len());
        let mut last_err: Option<ScrupleError> = None;
        for (pos, idx) in order.into_iter().enumerate() {
            let url = Self::build_request_url(&urls[idx], &path, eff_proxy);
            let resp = match self.transport.get(&url).await {
                Ok(r) => r,
                Err(e) => {
                    self.advance_guardian_cursor(urls.len());
                    last_err = Some(ScrupleError::from(e));
                    continue;
                }
            };
            let parsed: MerkleRootResponse = match decode_gateway_response(resp) {
                Ok(v) => v,
                Err(e) => {
                    self.advance_guardian_cursor(urls.len());
                    last_err = Some(e);
                    continue;
                }
            };
            match verify_merkle_root_response(
                info,
                &parsed,
                Some(tree_id),
                require_active,
                min_epoch_id,
                min_epoch_ts,
            ) {
                Ok(()) => {
                    if pos > 0 {
                        self.guardian_cursor.store(idx, Ordering::Relaxed);
                    }
                    return Ok(parsed);
                }
                Err(e) => {
                    self.advance_guardian_cursor(urls.len());
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidAttestation(format!(
                "no guardian returned a valid attested root for tree {tree_id}"
            ))
        }))
    }

    pub(crate) async fn fetch_verified_subtree_path(
        &mut self,
        fed_id: &Hash32,
        tree_id: u32,
        leaf_index: u32,
        expected_cm: &Hash32,
        known_root: Option<&MerkleRootResponse>,
    ) -> ScrupleResult<(MerklePath, Hash32)> {
        let fed_key = hex::encode(fed_id);
        let rec = self.federation_rec(fed_id)?.clone();
        let bucket_index = leaf_index / SUBTREE_BUCKET_SIZE;
        let sub_key = FederationRecord::subtree_key(tree_id, bucket_index);
        let eff_proxy = self.effective_cors_proxy(rec.cors_proxy_url.as_deref()).map(str::to_string);
        let mut last_err = None;

        for attempt in 0..SUBTREE_SYNC_MAX_ATTEMPTS {
            let mut root_resp = match known_root {
                Some(kr) if attempt == 0 && kr.tree_id == tree_id => kr.clone(),
                _ => {
                    self.fetch_verified_root_failover(
                        &rec.info,
                        &rec.guardian_urls,
                        rec.cors_proxy_url.as_deref(),
                        tree_id,
                        Some(rec.last_attested_epoch_id),
                        Some(rec.last_attested_epoch_timestamp),
                    )
                    .await?
                }
            };

            let cached = self
                .state
                .federations
                .get(&fed_key)
                .and_then(|f| f.cached_subtrees.get(&sub_key))
                .filter(|s| {
                    s.anchor_root == root_resp.anchor_root
                        && s.bucket_height == SUBTREE_BUCKET_HEIGHT
                })
                .cloned();

            if let Some(s) = cached {
                match verify_and_extract_subtree_path(
                    &rec.info,
                    &s,
                    &root_resp,
                    leaf_index,
                    expected_cm,
                    Some(rec.last_attested_epoch_id),
                    Some(rec.last_attested_epoch_timestamp),
                ) {
                    Ok(path) => {
                        self.record_attested_epoch(
                            fed_id,
                            root_resp.epoch_id,
                            root_resp.epoch_timestamp,
                        );
                        return Ok((path, s.anchor_root));
                    }
                    Err(err) => {
                        if let Some(f) = self.state.federations.get_mut(&fed_key) {
                            f.cached_subtrees.remove(&sub_key);
                        }
                        last_err = Some(err);
                    }
                }
            }

            // Per-guardian failover verifying subtree leaves and `bucket_height == 10` INSIDE
            // the guardian loop so a Byzantine Guardian 0 returning HTTP 200 with corrupt leaves
            // or `bucket_height = 0` immediately fails over to honest Guardians 1..N-1 without
            // ever poisoning `cached_subtrees`!
            let path = format!("/v1/merkle/subtree/{tree_id}/{bucket_index}");
            let order = self.ordered_guardian_indices(rec.guardian_urls.len());
            for (pos, idx) in order.into_iter().enumerate() {
                let url = Self::build_request_url(&rec.guardian_urls[idx], &path, eff_proxy.as_deref());
                let resp = match self.transport.privacy_get(&url).await {
                    Ok(r) => r,
                    Err(e) => {
                        self.advance_guardian_cursor(rec.guardian_urls.len());
                        last_err = Some(ScrupleError::from(e));
                        continue;
                    }
                };
                let fresh: MerkleSubtreeResponse = match decode_gateway_response(resp) {
                    Ok(v) => v,
                    Err(e) => {
                        self.advance_guardian_cursor(rec.guardian_urls.len());
                        last_err = Some(e);
                        continue;
                    }
                };
                let effective_root = if fresh.anchor_root != root_resp.anchor_root {
                    match self
                        .fetch_verified_root_failover(
                            &rec.info,
                            &rec.guardian_urls,
                            rec.cors_proxy_url.as_deref(),
                            tree_id,
                            Some(rec.last_attested_epoch_id),
                            Some(rec.last_attested_epoch_timestamp),
                        )
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            last_err = Some(e);
                            continue;
                        }
                    }
                } else {
                    root_resp.clone()
                };

                match verify_and_extract_subtree_path(
                    &rec.info,
                    &fresh,
                    &effective_root,
                    leaf_index,
                    expected_cm,
                    Some(rec.last_attested_epoch_id),
                    Some(rec.last_attested_epoch_timestamp),
                ) {
                    Ok(merkle_path) => {
                        if pos > 0 {
                            self.guardian_cursor.store(idx, Ordering::Relaxed);
                        }
                        self.record_attested_epoch(
                            fed_id,
                            effective_root.epoch_id,
                            effective_root.epoch_timestamp,
                        );
                        if fresh.anchor_root == effective_root.anchor_root
                            && fresh.bucket_height == SUBTREE_BUCKET_HEIGHT
                        {
                            self.cache_subtree_bounded(&fed_key, sub_key, fresh.clone());
                        }
                        return Ok((merkle_path, fresh.anchor_root));
                    }
                    Err(err) => {
                        // Byzantine guardian returned invalid subtree/bucket_height: advance
                        // cursor and try the next guardian without caching!
                        self.advance_guardian_cursor(rec.guardian_urls.len());
                        last_err = Some(err);
                    }
                }
            }
            // Refresh root_resp on next outer retry if epoch rolled over mid-fetch.
            root_resp = self
                .fetch_verified_root_failover(
                    &rec.info,
                    &rec.guardian_urls,
                    rec.cors_proxy_url.as_deref(),
                    tree_id,
                    Some(rec.last_attested_epoch_id),
                    Some(rec.last_attested_epoch_timestamp),
                )
                .await?;
            let _ = root_resp;
        }
        Err(last_err.unwrap_or_else(|| {
            ScrupleError::InvalidSubtree("failed to synchronize matching Merkle subtree".into())
        }))
    }

    pub(crate) fn record_attested_epoch(&mut self, fed_id: &Hash32, epoch_id: u64, epoch_timestamp: u64) {
        let fed_key = hex::encode(fed_id);
        if let Some(f) = self.state.federations.get_mut(&fed_key) {
            if epoch_id > f.last_attested_epoch_id {
                f.last_attested_epoch_id = epoch_id;
            }
            if epoch_timestamp > f.last_attested_epoch_timestamp {
                f.last_attested_epoch_timestamp = epoch_timestamp;
            }
        }
    }

    pub(crate) fn cache_subtree_bounded(
        &mut self,
        fed_key: &str,
        sub_key: String,
        subtree: MerkleSubtreeResponse,
    ) {
        const MAX_CACHED_SUBTREES_PER_FED: usize = 16;
        if let Some(f) = self.state.federations.get_mut(fed_key) {
            if f.cached_subtrees.len() >= MAX_CACHED_SUBTREES_PER_FED
                && !f.cached_subtrees.contains_key(&sub_key)
                && let Some(oldest_key) = f.cached_subtrees.keys().next().cloned()
            {
                f.cached_subtrees.remove(&oldest_key);
            }
            f.cached_subtrees.insert(sub_key, subtree);
        }
    }
}
