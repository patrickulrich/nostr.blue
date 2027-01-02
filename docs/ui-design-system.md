# nostr.blue UI Design System

Reference guide for the visual language, motion system, navigation chrome, creation flows, and preference persistence conventions used across `nostr.blue`. New components and screens should follow these patterns so web, desktop, and mobile feel like one cohesive product.

---

## 1. Visual Language & Surfaces

- **Theme-first semantic tokens**: Build surfaces from Tailwind semantic tokens defined in `tailwind.css` (`bg-background`, `bg-card`, `bg-muted`, `bg-accent`, `text-foreground`, `text-muted-foreground`, `border-border`) so every component harmonizes automatically across Light and Dark themes.
- **Signature brand accent**: Use `nostr.blue` luminous blue (`from-blue-500 to-blue-600`, `text-blue-500`, `bg-blue-500/12`, `shadow-blue-500/30`) for primary calls to action (such as the global `+` create trigger, active nav highlights, and context-aware rings).
- **Theme-Tinted frosted orbs (`.nb-orb-surface`)**: Circular action/app discs use a translucent card surface (`color-mix(in srgb, hsl(var(--card)) 92%, transparent)` + `backdrop-filter: blur(14px)`), crisp `1.5px` theme border, subtle top inner highlight, and a colored category icon accent — avoiding flat, oversaturated multi-color button blobs.
- **Context highlight (`.nb-orb-context`)**: When an orb reflects the currently open section, elevate it with a crisp blue ring (`rgba(59, 130, 246, 0.85)`), soft halo, a small top-right blue status dot, and a blue label pill (`bg-blue-500 text-white`).
- **Active nav states**: Use soft tinted pills (`bg-blue-500/12 text-blue-500 font-semibold`) rather than bold-only text changes.
- **Icons & chrome typography**: Use SVG components from `crates/icons` (`crate::components::icons::*`) for all navigation, header, and menu chrome. Avoid raw emojis (`🔄`) or raw Unicode arrows (`▲`, `▼`, `☰`) in persistent shell controls.
- **Always-visible labels on touchable orbs**: Never rely solely on HTML `title` tooltips to explain circular icon actions — pair orbs with compact pill labels (`.nb-orb-label`) or visible captions so touch and desktop users never have to guess.

---

## 2. Motion & Accessibility

- **Spring choreography**:
  - Open transitions use an overshoot spring curve: `cubic-bezier(0.34, 1.56, 0.64, 1)` (320–390 ms) with 24–28 ms per-item stagger (`--delay-in`).
  - Close transitions use a brisk ease-out curve: `cubic-bezier(0.4, 0, 0.2, 1)` (260–280 ms) in reverse stagger (`--delay-out`).
  - Keep animated overlay containers mounted and toggle visibility via CSS classes (`.nb-arc-open`, `.nb-more-open`) with `visibility` delay on close and dynamic `tabindex` / `aria-hidden` so both open and close transitions animate smoothly without leaving invisible focus traps.
- **Trigger morph**: The global `+` trigger rotates smoothly `45deg` into `×` (`.nb-create-trigger-open .nb-create-plus-icon`) so closing the menu has an unmistakable visual affordance.
- **Reduced motion**: Every custom animation must have a `@media (prefers-reduced-motion: reduce)` override in `tailwind.css` collapsing motion to a brief (`~100ms`) fade with zero spatial travel.
- **Keyboard & Android Back**:
  - Register transient overlays in `src/stores/ui/back_navigation.rs` so `Escape` (handled in `Layout`) and Android hardware Back step cleanly through stacked layers (`Customizer → All Apps → Drawer → Create More → Create Arc → Closed`).
  - Use `Modal` / `Sheet` from `crates/ui` for blocking dialogs and drawers so focus-return and z-index layering stay unified.

---

## 3. Minimalist Scrollbars

Never leave heavy default gray OS block scrollbars in sidebars, drawers, popovers, or modals:

- **`.scrollbar-minimal`**: Use on navigation sidebars, the `All Apps` / `Fast Pass` directory, and drawers. Invisible at rest; reveals a sleek `4px` pill-rounded translucent thumb (`hsl(var(--muted-foreground) / 0.28)`) on hover or keyboard focus, with transparent tracks and hidden arrow buttons.
- **`.scrollbar-styled`**: Use on scrollable modals, sheets, and sub-menus. Always uses a `5px` pill-rounded translucent thumb (`hsl(var(--muted-foreground) / 0.22)` → `0.45` on hover) on a transparent track.
- **`.scrollbar-hide`**: Reserve only for horizontal pill rails / carousels where scrollbars add clutter.

---

## 4. Responsive Shell & Navigation Chrome

All three responsive tiers share one unified overlay system mounted at the root of `src/routes/layout.rs` (escaping sidebar `overflow-y` clipping):

- **Desktop (`>= 1024px`, `w-[260px]` left sidebar)**:
  - Compact brand header + `PublishQueueIndicator`.
  - Pinned primary rail (`text-[15px]`, `scrollbar-minimal`, default 8 slots: `Home, Explore, Notifications, Messages, Photos, Verts, Articles, Music` for new accounts) + a single **`All Apps`** trigger.
  - Sticky footer (never scrolls off-screen): luminous blue **`+ Create`** pill (with subtle context badge on specialty sections) + compact **Account / Profile & Settings pill**.
- **Tablet (`640px..1024px`, `w-[72px]` compact rail)**:
  - Core icons + `All Apps` (`GridIcon`) + bottom-anchored circular blue `+` trigger + user avatar/settings.
- **Phone (`< 640px`)**:
  - **Single `52px` sticky top bar**: On Home, `HomeFeedHeader` renders the unified bar (`MobileMenuAvatarTrigger` on left, feed switcher centered, `PublishQueueIndicator` + `FilterIcon` + `RefreshIcon` on right) — never double-stack a shell header above a feed header, and never duplicate `Search` when it lives in the bottom bar. On Home mobile, collapse the inline `NoteComposer` into a compact 1-line tap-to-expand strip so posts appear immediately above the fold.
  - **5-slot `MobileBottomBar`** (`Home | Search | + | Notifications | Messages`) with an elevated `-mt-4` `48px` blue `+` center disc (`z-[46]`).
  - **True-bottom `PersistentMusicPlayer`**: The docked music player bar stays anchored at `bottom: 0` (`z-50`). `MobileBottomBar` lifts cleanly directly above it via `--mobile-nav-bottom-offset` (`calc(76px + var(--safe-area-bottom))`), omitting duplicate bottom safe-area padding when stacked. `<main>` uses `pb-mobile-shell` on phone and `pb-safe-player` on `sm:`+ so feed content never hides behind the stacked bars.
- **Top Status & Warning Banners (Status-Bar / Camera-Cutout Rule)** (`src/routes/layout.rs`, `src/components/{offline_banner,relay_auth_banner}.rs`, `src/components/mostro/urgent_trade_banner.rs`):
  - **Never render warning or prompt banners flush at `top: 0` without safe-area clearance**: Android edge-to-edge WebView draws beneath the OS status bar and camera cutout (`--safe-area-top`), which obscures controls and text placed above the header.
  - **Shell warning dock (`RelayAuthBanner`, `MostroUrgentTradeBanner`)**: Mount non-blocking shell warnings inside the single layout dock (`fixed inset-x-0 sm:start-[72px] top-[var(--mobile-shell-header-height)] z-[42] lg:static lg:inset-auto lg:start-auto lg:top-auto lg:z-auto shrink-0 flex flex-col`, where `--mobile-shell-header-height` is `calc(var(--safe-area-top) + 52px)`). On `< lg`, active warnings dock directly beneath the `52px` safe-area header across both standard and custom-header routes without colliding with the camera cutout or introducing a double safe-top gap; on `>= lg` they flow statically at the top of `<main>`. Always give floating banners an opaque frosted surface (`bg-background/95 backdrop-blur-md shadow-md lg:shadow-none`) over their inner accent tint so text remains legible over scrolling feeds and media.
  - **Top-edge system banners (`OfflineBanner`)**: Any global banner that intentionally pins to `top: 0` (`z-[60]`) must apply `pt-safe-top` on its outer container and keep text padding (`py-1.5 px-4`) on an inner wrapper so copy always clears the status bar and camera cutout.
- **Full-Bleed Fixed Viewports & Bottom-Chrome Alignment** (`tailwind.css`, `src/routes/layout.rs`, `src/components/viewers/video_viewer/verts_player.rs`):
  - **Never use raw `fixed inset-0` for full-bleed routes that coexist with persistent bottom navigation or the docked music player**: Because `MobileBottomBar` (`z-[46]`) and `PersistentMusicPlayer` (`z-50`) sit above `z-40` route surfaces, an unconstrained `fixed inset-0` player lets bottom chrome cover lower video metadata, creator avatars, action rails, and progress scrubbers.
  - **Constrain to bottom chrome via `bottom-verts-chrome`**: Use `fixed inset-x-0 top-0 bottom-verts-chrome sm:bottom-[var(--persistent-player-offset,0px)] z-40` on full-bleed media stages (like `VertsPlayer`). In `tailwind.css`, `@utility bottom-verts-chrome` binds `bottom: var(--mobile-bottom-chrome-height, calc(3.5rem + var(--safe-area-bottom)))`, which `Layout` sets dynamically to `calc(3.5rem + 76px + var(--safe-area-bottom))` whenever `PersistentMusicPlayer` is docked and `calc(3.5rem + var(--safe-area-bottom))` otherwise.
  - **Internal safe spacing**: Apply `pt-safe-top` on the viewport's own top frosted chrome bar and maintain clear bottom breathing room above interactive scrubbers (`pb-8 sm:pb-6` on the metadata/action overlay above the `bottom-0` scrubber strip) so creator info, captions, and seek controls never collide with bottom bars.
  - **Blocking full-screen overlays**: Reserve `z-50+` edge-to-edge overlays (`Modal`, `Sheet`, `MediaLightbox`, `StoryViewer`) strictly for transient dialogs/lightboxes that intentionally cover shell navigation and register with `src/stores/ui/back_navigation.rs`.
- **Shared Layout Chrome CSS Custom Properties** (defined on the `Layout` root in `src/routes/layout.rs` and `tailwind.css`):
  - `--safe-area-top` / `--safe-area-bottom`: Device inset tokens (`env(safe-area-inset-*, 0px)`, populated by native Android insets).
  - `--mobile-shell-header-height`: `calc(var(--safe-area-top) + 52px)` — anchor point for `< lg` floating warning banners and sticky sub-bars beneath the unified `52px` mobile header.
  - `--persistent-player-offset` / `--mobile-nav-bottom-offset`: `calc(76px + var(--safe-area-bottom))` when the docked music player is visible, `0px` otherwise.
  - `--mobile-bottom-chrome-height` (utility `.bottom-verts-chrome`): Total height of stacked phone bottom chrome (`MobileBottomBar` + optional docked `PersistentMusicPlayer` + `--safe-area-bottom`) for constraining full-bleed `z-40` viewports.
- **Frosted `All Apps` Directory & `Fast Pass`** (`src/routes/app_directory.rs`):
  - Shared across the Desktop/Tablet popover and the Phone slide-out drawer.
  - Layout order: **Search / Jump input** → **Fast Pass** (6 or 8 user-customizable quick-access orbs with inline `Edit` / `Done` right in the card header) → categorized orb sections (**Media & Live**, **Community & Reading**, **Tools, Money & Life**) → always-visible **`Customize Sidebar`** footer button.

---

## 5. Global `+` Create Launcher & Page-Level Creation Rule

- **Raised `4 + 3` double arc** (`src/components/create_launcher.rs`):
  - 4 outer orbs + 3 inner orbs (slot 5, inner-center **Keystone** slot 6, and always-pinned `More` slot 7).
  - On phones, inner-left and inner-right sit at `y = -86px` relative to the `+` center (`bottom: 38px`) so their bottom pill labels rest cleanly above the `56px` bottom bar with no overlap.
  - **Context-aware Keystone rule**: If the active route’s native creator is already one of the user’s 6 primary orbs, highlight it in place without shifting slots. Otherwise (when `context_aware` is enabled), surface it in the inner-center Keystone slot and float the displaced 6th action to position #1 of `More`.
  - **`More` sub-menu**: Opens a frosted orb-grid card (matching the exact `.nb-orb-surface` aesthetic) with `← Back` and `Edit` (launching `CreateMenuCustomizerModal`).
- **No redundant page-level `+` buttons**:
  - Do **not** add floating corner `+` FABs or top-header `+ Create / New …` buttons to section home pages whose creation flow is already covered by the global `+` context-aware keystone.
  - **Keep** helpful empty-state CTAs (*“No recipes yet — Create your first”*) and scoped sub-resource actions bound to a specific parent entity (e.g., *New Issue/PR/Discussion* inside a specific repo, *Fork* recipe, *Reply* to a note, Blossom *Upload*, or the inline add-story avatar ring in `StoriesRail`).

---

## 6. Preference Storage & Sync Rules

User navigation & menu preferences (`sidebar`, `fast_pass`, `create_menu`) live inside the unified encrypted NIP-78 `UserPrefsBlob` (`kind 30078`, `d`-tag `nostr.blue/prefs` in `src/stores/user_prefs/blob.rs`):

1. **Forward-compatible string IDs**: Store customizable action/shortcut lists as string IDs (`Vec<String>`) with `#[serde(default)]` and preserve unknown or compile-disabled feature IDs on edit round-trips so Play Store (`--features playstore`) or lean builds never erase slots configured on a full build.
2. **Local-first optimistic saves**: Update reactive signals and the **pubkey-scoped** sanitized cache (`nostr.blue/prefs/{pubkey}`) synchronously on edit, then enqueue debounced encrypted NIP-78 sync when authenticated — never block customizer UIs on `ensure_relays_ready()`.
3. **Cache freshness on all 3 paths**: Keep `nostr.blue/prefs/{pubkey}` refreshed on initial load (`load.rs`), local publish (`save.rs` + optimistic helpers), and live cross-device updates (`sidecar.rs`), and hydrate synchronously at boot in `main.rs` immediately after `auth_store::init_auth()`.
4. **Logout hygiene**: Every new `GlobalSignal` must be registered in `src/stores/account_reset.rs` (reset in `reset_nip78_preference_signals()` for account-scoped preferences, or listed in the UI-only allowlist for transient overlay toggles).
5. **Settings & Onboarding discoverability**: Expose menu customization directly under **Settings → Navigation & `+` Create Menu** (`src/routes/settings/home.rs`) and introduce the `+` launcher + Settings customization on Step 6 of `/welcome` (`WelcomeStep::ControlsTour`).

---

## 7. Composers & Creation Studios (`src/components/composer/`)

All `/new` and `/create` routes (plus inline note/reply composers) follow one DRY composition architecture:

1. **Universal `ComposerShell`**: Wrap full-page creation routes in `ComposerShell` (`src/components/composer/shell.rs`) with its matching `CreateAction` (rendering the theme-tinted orb badge in the frosted `bg-background/85 backdrop-blur-xl` sticky header), luminous blue gradient primary CTA (`from-blue-500 to-blue-600`, disabled semantic `bg-muted text-muted-foreground` — never `bg-gray-300`), `min-h-dynamic-screen`, `pb-mobile-shell sm:pb-safe-player`, `Ctrl/Cmd + Enter` submit shortcut, and unified `CLIENT_INITIALIZED` + `HAS_SIGNER` gating (rendering `ComposerAuthCard` — never raw `"Redirecting..."` `h-screen` flashes or `auth_store::get_pubkey()` checks).
2. **Shared Form Primitives**: Group fields inside `ComposerCard`, label with `ComposerField`, use interactive `ComposerTagChips` instead of comma-separated hashtag inputs, use `ComposerSegmentedControl` for Write/Preview or format switches, and use `ComposerMediaTray` for Blossom uploads with reorder controls and per-item NIP-92 `imeta` alt-text.
3. **High-Class Nostr Tooling (`NostrPublishOptionsBar` + `PublishOptions`)**: Expose protocol controls through the compact pill bar + expandable drawer (`NIP-36` content warnings, `NIP-70` protected events with live `NIP-42` write-relay checking, `NIP-57` zap splits with cached profile search and Lightning-address warnings, Zapraiser targets, `NIP-37`-backed scheduled publishing, *Announce to feed* Kind 1 promotion, write-relay transparency, and raw Nostr event tag inspection).
4. **Inline & Full-Page Note Parity**: `/notes/new` (`NoteNew`) and the Home inline `NoteComposer` share the exact same `UseComposerEditor` + `ComposerBody` + Nostr options stack so neither surface lags behind the other.
5. **Dioxus 0.7 Optional-Callback Safety**: Never place a bare component with an `Option<EventHandler>` prop (such as `Link`'s `onclick` or `PinMosaicGrid`'s `on_pin_to_board`) in an `if / else` where one branch omits the handler and the other passes an inline closure — use a scope-owned `use_callback` symmetrically across branches or wrap the branches in distinct container elements (preventing `dioxus-core` `ValueDroppedError` panics on `None -> Some -> Some` diffs).

---

## 8. Hub & Feed Page Anatomy (Cumulative Standard)

Unified patterns distilled across Home (`/`), Photos (`/photos`), Videos & Live (`/videos`, `/videos/live`), Music (`/music`), Podcasts (`/podcast`), and Radio (`/radio`):

### A. Unified `52px` Frosted Sticky Headers
- **Single-bar mobile rule**: Routes opted into `has_custom_mobile_header` (`src/routes/layout.rs`: Home, Photos, Code, Marketplace, Mostro P2P routes + `SettingsMostro`, NIPs, Wiki, Publications, Citations, and `npub1…`/`nprofile1…` Profiles) — plus `AddressViewer` detail views that set `ADDRESS_CUSTOM_HEADER_ACTIVE` (reset on `use_drop`) — render their own `52px` frosted bar (`sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0`) so mobile never double-stacks a shell header above a page header.
- **Required mobile slots on custom headers**: `MobileMenuAvatarTrigger` (`lg:hidden`) on the left (or an SVG `ArrowLeftIcon` Back button on detail/profile views) and `PublishQueueIndicator` (`lg:hidden`) on the right.
- **Audio Suite headers**: Use `.nb-audio-header` (`backdrop-filter: blur(18px)`) with `.nb-font-editorial` `<h1>` display titles, rounded-full search pills, and optional `.nb-orb-surface` category emblems.
- **Zero Unicode/emoji chrome**: Use `crates/icons` SVGs (`ChevronDownIcon`, `CheckIcon`, `FilterIcon`, `RefreshIcon`, `ShieldIcon`, `ArrowLeftIcon`, `SearchIcon`) — never raw `▲`/`▼`/`✓`/`🔄` characters.

### B. Switcher Popover & Custom-Feed-First Quick Rail
- **Anchored popovers**: Always pair floating switchers and filter menus with `PopoverBackdrop` (`crates/ui`) and `.scrollbar-styled` inside a `rounded-2xl bg-card border border-border shadow-xl` panel using `text-[11px] font-semibold uppercase tracking-wider text-muted-foreground` section headers.
- **Maximize room for user-curated feeds**: On Home, the Row-2 quick-switch rail (`h-10 border-t border-border/50 overflow-x-auto scrollbar-hide`) is dedicated to `Following · Replies · [Pinned Custom Feeds]` (+ inline `WoT` toggle on open feeds + compact `+` manage trigger). Secondary/discovery sources (`Global`, NIP-51 People Lists, Favorite Relays, Relay Sets, and validated `wss://` quick-jump) live in the Row-1 switcher popover.
- **Feed-type chrome parity**: When viewing a Custom Feed on Home, expose a direct `Edit feed` button in the header that opens `CustomFeedManagerModal` directly on that definition; when viewing standard Home feeds, show the Content Types filter popover.

### C. Navigation, Width Tiers & Card Framing
- **Control hierarchy**:
  - *Major view switches*: Underline tabs (`border-b-2 border-primary`, `ProfileTabButton`, `DiscoveryTabs`).
  - *Quick filters / genres / categories*: Horizontal `.scrollbar-hide` pill rails (`bg-primary/15 text-primary` or `bg-blue-500 text-white` active state).
  - *View mode toggles*: Segmented track (`p-0.5 rounded-full bg-muted/70 border border-border/60`, active `bg-background text-foreground shadow-2xs`).
  - *Active filter tags*: Removable chips (`bg-primary/10 text-primary rounded-full`) with clear button.
- **Adaptive width tiers**:
  - Focused feed / profile column: `max-w-[600px]` (with `RightDiscoverySidebar` on `xl:`)
  - Editorial journal with vertical timeline spine & day chapters: `max-w-[660px]`
  - Contact-sheet media grid: `max-w-[1040px]` (dynamic wide-mode flags MUST reset in `use_drop`)
  - Audio Suite hubs & artist/album detail pages: `max-w-6xl`
  - Wide video & live discovery grids: `max-w-[1600px]`
- **Cards, media & states**:
  - Elevated cards use `rounded-2xl bg-card border border-border/60 shadow-xs`; compact grid cards use `rounded-xl` with `aspect-square` / `aspect-video` / `aspect-[9/16]`.
  - Hover-only video previews mount `<video>` only while hovering (zero idle preload cost); touch overlays use `opacity-100 sm:opacity-0 sm:group-hover:opacity-100 pointer-coarse:opacity-100`.
  - Wrap media with `SensitiveGuard` + `ResilientImage` / `EncryptedMediaImage`.
  - Use geometry-matched skeletons (`NoteCardSkeleton`, `PhotoCardSkeleton`, `ArticleCardSkeleton`, `PackCardSkeleton`) instead of full-page spinners, `.nb-orb-surface` circular SVG icons for empty/error states, `NewItemsNotice` for buffered real-time updates, and `LoadMoreNotice` for retryable pagination errors.

### D. Feed & Data-Loading Engineering Standard
- **Readiness gating**: Gate authenticated fetches/subscriptions on `CLIENT_INITIALIZED` + `HAS_SIGNER` + `USER_RELAYS_APPLIED`; never treat `auth_store::get_pubkey()` as readiness.
- **Pre-filter cursors & SWR**: Compute `oldest_cursor` and `reached_end` from raw pre-filter relay pages so filtered/sparse pages never stall pagination. Paint cached/DB items immediately, never wipe painted lists on transient refresh errors, and partition cache keys by content-type/definition/WoT fingerprint.
- **O(1) list diffing & viewport engagement**: Pass `Rc<Vec<T>>` into memoized list bodies comparing `Rc::ptr_eq`, window long lists with `use_windowed_list_scoped` + `nb-virtual-item` (`contain: style` only so popovers are never clipped), and drive engagement counts via one shared `use_viewport_engagement_observer` + `spawn_coalesced_count_flush` (`<= 20` IDs/batch) with `managed_counts: true` on cards.
- **Uniform non-note wrapping**: Wrap every feed kind (photos, videos, articles, polls, highlights, live streams) in the same mute/block filter, repost attribution header, follow-report banner, and `data-event-id` engagement anchor as `NoteCard`.

---

## 9. Identity, Profiles & Living Avatars

Standards governing user identity across shell chrome (`Sidebar`, mobile drawer, Settings → Saved Accounts) and the Profile Viewer (`/npub1…`, `/nprofile1…`):

1. **Immediate Kind-0 Hydration & Zero Raw Hex**:
   - Normalize `npub1…`, `nprofile1…`, and hex inputs to canonical 64-char hex at route entry, and record `nprofile` relay hints behind NIP-65 as supplementary fallbacks (`coverage::record_relay_hints`).
   - Persist lightweight display previews (`display_name`, `name`, `picture`, `nip05`) in `account_roster` and hydrate the signed-in user + saved roster immediately on boot, login, and account switch so shell avatars and names render on frame 0 without visiting `/profile`.
   - Whenever Kind-0 is still absent, format fallback identities via `format_npub_short` (`npub1…`) — never display raw hex pubkeys in primary UI, and never duplicate the same fallback string on both primary and secondary lines.
2. **Visible Verified NIP-05 (`Nip05Badge`)**:
   - Always display the formatted NIP-05 address (`_@example.com` → `example.com`, `alice@example.com` as-is) directly beside its verification icon: emerald `CheckCircleIcon` (clickable to copy), muted spinner while verifying, destructive `XCircleIcon` + strikethrough on mismatch, and amber `AlertTriangleIcon` clickable to retry on transient failure.
3. **Hero Banner & Aligned Action Row**:
   - Render valid banner images as clickable Lightbox zoom targets (`h-36 sm:h-48`); fall back to a calm theme-harmonized brand gradient (`.nb-audio-ambient-halo` inspired, always sanitized via `css_safe_url`) rather than saturated rainbow gradients.
   - Align the action cluster (`Edit Profile` / `Follow` + `Zap` + `DM` + `Add to List` + `QR`) directly beside the lower half of the overlapping avatar (`-mt-12 sm:-mt-14`) to eliminate dead vertical voids above the display name.
   - Style the display name with `.nb-font-editorial text-2xl font-bold tracking-tight`, accompanied by NIP-24 `pronouns`, SVG `CpuIcon` `Bot` badge, `Follows you` pill, 1-click copyable `npub` pill, and `"Active X ago"` indicator.
4. **3-State Living Hero Avatar**:
   - **Priority 1 (`LIVE`)**: Red `ring-4 ring-red-500` + clickable red `LIVE` badge pill, plus a compact `"Story"` pill beside it if active 24h stories also exist.
   - **Priority 2 (Active 24h Stories)**: Wrap the hero avatar directly in responsive `StoryRing` (segmented SVG arcs with emerald Close Friends segments + corner star) — adding zero extra header height. Clicking opens `StoryViewer`; `"View profile photo"` remains accessible in `ProfileActionsMenu`.
   - **Priority 3 (Standard)**: Crisp `ring-4 ring-background` avatar zooming in `MediaLightbox` on click, with a subtle `+` corner orb on the viewer's own profile linking to `Route::StoryNew {}`.
5. **Dual-Touchpoint Ephemeral Media Placement**:
   - Keep `StoriesRail` on `/photos` and keep Home focused exclusively on `HomeLiveNowRail`.
   - On `/profile`, share one single 24h author-stories fetch (`load_profile_active_stories`, public + decrypted Close Friends) across both the Living Hero Avatar and a collapsible 9:16 **Story Frames strip** at the top of **Media → Photos** (jumping directly to the clicked slide via `start_story`).
6. **Profile Tabs & Structural Hygiene**:
   - Sticky tab bar offsets cleanly beneath the `52px` top bar (`sticky top-[calc(var(--safe-area-top)+52px)] lg:top-[52px]`).
   - Classify `Posts` vs `Replies` strictly via NIP-10 `is_thread_reply` (preserving quote/mention Kind-1 notes, Kind-6/16 reposts, and Kind-1111 topic roots in `Posts`; placing thread replies and Kind-1111 comments in `Replies`).
   - Preserve newest-like-first `reaction_times` ordering on `Likes`; display verified satoshi totals and relative timestamps (`format_relative_time_or`) on `Zaps`; provide `Mutual` (2-way conversations), `Relays` (`10002`/`10050`/`10063` with 1-click Home Relay Feed launch), and dynamic `Packs & Lists` (`39089` shared `PackCard` + public `30000` lists) auto-revealed via a single batched existence probe.
   - Keep auxiliary profile sections (`ProfileBadgesSection`, `ExternalIdentitiesSection`, `ProfileAttestationsSection`) zero-shift while loading, guard blocked users' Posts & Replies behind a reveal/unblock prompt, and lazy-mount all profile modals.

---

## 10. Web of Trust (WoT) as a Core Product Standard

Web of Trust is a first-class, user-sovereign trust layer across `nostr.blue` — never an opaque centralized ranking or silent censorship mechanism.

### A. Trust Architecture & Signals (`src/stores/social/wot_store.rs`)
1. **Decentralized signal stack**:
   - **Local 2-hop social graph** (`kind 3` contact lists hydrated from DB + bounded, gossip-storm-free background relay passes capped by `MAX_FOLLOWS` and `MAX_FOLLOWS_PER_EVENT`).
   - **User-configured NIP-85 Trusted Assertions** (`kind 10040` provider list + signed `kind 30382` user assertions including `rank`, `followers`, `first_created_at`, `reports_cnt_recd`, fetched on demand for visited profiles).
   - **Follow-authored NIP-56 reports** (`kind 1984` reports authored by direct follows against events or pubkeys).
   - **Opt-in Open Rank fallback**: External stats endpoints (`enable_brainstorm_wot`) are strictly opt-in fallbacks when no signed NIP-85 assertion exists.
2. **O(1) reactive lookup & `Inactive` guardrail**:
   - Read trust state reactively via `wot_store::get_trust_snapshot_tracked(&pubkey_hex)` / `explain_trust_tracked(&pubkey_hex)` backed by `WOT_TRUST_REGISTRY` (`GlobalEntityStore`).
   - **Mandatory `Inactive` rule**: When `TrustVerdict::Inactive` (logged out, zero follows, and no NIP-85 providers configured), UI surfaces **must never** render `"Outside your network"` labels, mute badges, or hide posts.

### B. Standard UI Touchpoints
1. **1-Tap Open-Feed WoT Toggle (`WotTogglePill` in `src/components/wot.rs`)**:
   - Every open discovery or relay-scoped feed (`Global`, `RelayFeed`, `RelaySetFeed`, `/photos` `Discover`/`Around Me`/`#hashtag`/`Relay`, and `/articles` `Global`/`Interests`/`#topic`/NIP-50 search) exposes the shared `WotTogglePill` (`ShieldIcon` + `WoT` / `WoT only`; `bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border-emerald-500/35` when active; neutral `bg-muted/60 text-muted-foreground` at rest), partitions its `FeedCacheKey` via `.with_fingerprint("wot")`, advances pagination cursors from raw pre-filter relay pages with sparse-page walking, and offers a 1-tap `"Show all …"` recovery CTA when 0 items match.
2. **Quiet Open-Feed Trust Micro-Cue (`WotAuthorCue` in `src/components/wot.rs`)**:
   - On unfiltered open feeds and comment/highlight rows (never on `Following`, `Close Friends`, `PeopleList`, or `Reading List`), pass `show_wot_cue: true` so cards from non-followed **trusted** authors render a quiet `ShieldIcon` (`emerald` for 2nd-hop mutuals, `sky` for NIP-85 Trusted) with an explanatory tooltip (`"In your network · Followed by K people you follow · Score S"` or `"Trusted via NIP-85 · Rank R"`). Keep direct follows, self, `Inactive`, and strangers visually quiet so open discovery stays calm and positive.
3. **Transparent Trust Pill & `ProfileTrustSheet` (`src/components/viewers/profile/trust_sheet.rs`)**:
   - On every non-own Profile header and `ArticleEditorialHero` byline (when WoT is active), render the clickable `ProfileTrustBadge` pill (`emerald` for Direct Follow / 2nd-hop mutuals, `sky` for NIP-85 Trusted, `muted` for Below Threshold / Outside Network) opening `ProfileTrustSheet` with full signal transparency (hop distance, mutual count, signed NIP-85 provider metrics, opt-in ORE fallback, follow-authored reports, and quick links to Attestations & Settings).
   - Pair it with the `"Followed by Alice, Bob, and K others you follow"` overlapping avatar stack (`wot_store::mutual_followers_of`) on Profile headers and `ArticleAuthorFooter` cards.
4. **WoT-Aware Social Lists, Comments & NIP-84 Highlights**:
   - **Social Lists (`FollowersModal`)**: Sort direct follows and 2nd-hop accounts to the top and expose an `"All" | "Known by you"` filter bar seeded from local mutuals.
   - **Comments (`CommentThreadSection`, `PhotoCommentsSheet`)**: When WoT is active, sort top-level commenters by trust tier (`OP → Self → Direct Follow → 2nd-hop / NIP-85 → Outside Network`), expose a `"Network first" | "All"` toggle when outside-network comments exist, and group consecutive outside-network runs via `wot_store::group_outside_network_runs` (vouching OP + self and preserving zap-exempt kinds via `wot_store::is_zap_exempt_kind`) behind a 1-tap expandable disclosure pill.
   - **NIP-84 Highlights (`ArticleHighlightsPanel`)**: Expose `All | Network | Mine` synced with inline prose highlight spans, trust-sort `All`, and exclude follow-reported highlights from painting over article prose.
5. **Uniform Follow-Authored Report Warnings & BUD-09 Reporting**:
   - Render `NoteFollowReportBanner` consistently across all feed card kinds (`NoteCard`, `MomentCard`, `ArticleCard`, `CommentRowItem`, `HighlightRailItem`, `ArticleEditorialHero`) and surface compact report indicators on grid tiles (`PhotoGridTile`) and `StoryViewer`.
   - Call `wot_store::ingest_live_report` immediately in both `report_post` and `report_user`, and pass media `sha256` `blob_hashes` into `ReportModal` on photo and story surfaces for BUD-09 Blossom reporting.

### C. Hub Roll-Out Checklist (Applying WoT Across Surfaces)
Completed hubs: **Home (`/`)**, **Profiles (`/npub1…`, `/nprofile1…`)**, **Photos & Stories (`/photos`, `PhotoViewer`, `StoryViewer`)**, **Videos & Live (`/videos`, `/videos/verts`, `/videos/live`)**, **Articles (`/articles`, `ArticleViewer`)**, **Bookmarks & Web Bookmarks (`/bookmarks`, `/webbookmarks`)**, **Polls (`/polls`)**, **Voice Messages (`/voicemessages`)**, **Badges (`/badges`)**, **Explore (`/explore`)**, **Search, Hashtags & Trending (`/search`, `/t/:tag`, `/trending`)**, **DVM Hub (`/dvm`)**, **Marketplace (`/marketplace`, `/marketplace/merchants`, `/marketplace/events`, `/marketplace/legacy`, `ShopProductViewer`, `ShopStorefront`)**, **NIPs & Protocol Specs (`/nips`, `NipDetail`)**, **Wiki (`/wiki`, `WikiDetail`)**, **Publications (`/publications`, `PublicationViewer`, `PublicationSectionViewer`)**, **Citations (`/citations`, `CitationViewer`)**, **Music, Podcasts & Live Radio (`/music`, `/podcast`, `/radio`)**, **Events (`/events`)**, **Topics (`/topics`, `/topics/popular`, `/topics/search`)**, **Packs (`/packs`)**, **Zap Goals (`/zapgoals`)**, and **Faith Community (`/faith`)**. When adding new discovery hubs or open feeds, apply this 5-point WoT checklist:
1. Add the shared `WotTogglePill` to every `Discover`, `Global`, `#topic`, or `Relay` feed header/rail, partition its `FeedCacheKey` via `.with_fingerprint("wot")`, and keep cursors pre-filter with sparse-page walking.
2. Enable `show_wot_cue` (`WotAuthorCue`) on open discovery cards while leaving `Following` / `Close Friends` / `Reading List` visually clean.
3. Wrap non-note cards with `NoteFollowReportBanner` (avoiding duplicates inside Home's `NonNoteFeedCardWrapper` via `show_report_banner: false`) so follow-authored NIP-56 warnings appear identically across all media types.
4. Reuse WoT-tiered sorting and `group_outside_network_runs` (`CommentThreadSection`, people pickers, search results, highlights, and notification filters), honoring `TrustVerdict::Inactive` gracefully.
5. Offer NIP-56 `report_post` (with BUD-09 `blob_hashes` where applicable) / `report_user` alongside mute/block in every author and content action menu.

---

## 11. Contextual AI Handoff & Local `QuickAiDrawer` Pattern

Surfaces across `nostr.blue` (Nostr notes, long-form articles, protocol specs, wiki articles, curated publications, Bible/Quran scripture, Web Bookmarks, Polls, Weather, and future hubs) share one structured AI handoff pattern that keeps users anchored on their current screen instead of forcing a destructive route jump to `/ai-chat`:

1. **Structured `AiContextPayload` (`src/stores/ui/ai_chat_seed_store.rs`)**:
   - Separate **user-facing Context Card fields** (`kind: AiContextKind` — including `Spec`, `Wiki`, `Publication`, `Note`, `Article`, `Scripture`, `Poll`, `Weather`, `Bookmark`, `title`, `subtitle`, concise `excerpt` capped around `240–280` characters, and optional `source_route`) from **hidden LLM grounding** (`system_context`).
   - Pack rich domain grounding into `system_context` (e.g., author metadata, `note1`/`nevent1`/`naddr1` identifiers, reply/quote tags, ±2 surrounding verses or ayahs for scripture, article summary, live poll tallies, or multi-day weather + AQI outlook) so the model answers accurately while keeping the visible transcript clean. Never inject giant raw prompt boilerplate as a fake `User` message bubble.
   - Attach `3–4` domain-tailored 1-tap `AiQuickPrompt` chips (`Explain`, `Summarize`, `Fact-check`, `Historical context`, `Cross-references`, `Analyze options`, `What to wear`, etc.).
2. **Local-First `QuickAiDrawer` (`src/components/quick_ai_drawer.rs`)**:
   - Trigger via `ai_chat_seed_store::open_quick_ai(payload)` with **zero** `"Start a new AI chat?"` confirmation dialogs and **zero** navigation loss.
   - The global `QuickAiDrawer` mounts lazily at the root of `Layout` (`src/routes/layout.rs`) only while `ACTIVE_QUICK_AI_CONTEXT` is `Some(...)`, rendering a right-side `Sheet` on desktop and a bottom-friendly slide-over sheet on mobile.
   - Displays the pinned Context Card at the top, 1-tap `AiQuickPrompt` chips, real-time SSE streaming with a **Stop** button, compact model selector, and a **"Continue in Full AI Chat"** action (`promote_quick_ai_session`) that promotes the pinned context + live messages + draft input into a new thread on `/ai-chat` without overwriting existing saved threads.
3. **Feature Gating & Decoupled Workspace Crates**:
   - Always gate AI handoff triggers in the main crate behind `#[cfg(feature = "ai_chat")]` with an explicit `#[cfg(not(feature = "ai_chat"))]` empty fallback so builds without `ai_chat` compile with zero warnings.
   - In decoupled workspace crates (such as `crates/weather`), never depend directly on `ai_chat`; expose an optional callback prop (`#[props(default)] on_ask_ai: Option<EventHandler<...>>`) and wire `open_quick_ai(...)` in the thin route wrapper inside `src/routes/`.
4. **Play Store & Variant Safety**:
   - Both `/ai-chat` and `QuickAiDrawer` must preserve BYOK provider support when `direct_digital_payments` is disabled (`playstore` variant) and render the mandatory `Report` control on every assistant reply.

---

## 12. Unified Multi-Rail Payments & Wallet Architecture

> **Deep dive**: See [`docs/guide/payments-and-wallets.md`](guide/payments-and-wallets.md) for the architectural overview and [`docs/guide/wallet-api-reference.md`](guide/wallet-api-reference.md) for the complete Rust API reference and copy-paste adoption recipes.

`nostr.blue` treats payments as a **user-sovereign, multi-asset, multi-rail system** rather than locking users into a single wallet. A user can turn payments completely off, enable one wallet, or run any combination side-by-side (Dual On-Chain Bitcoin L1 [BIP-84 Native SegWit default + NIP-BC Taproot], Spark Lightning, Cashu Direct/P2PK, Cashu → Lightning melt incl. NUT-25 BOLT12, NWC NIP-47 incl. NIP-B1 BOLT12, CLINK Debits `kind:21002` + CLINK Offers `kind:21001`, Bitcoin Cash BIP-44 L1, Scruple SIP-0002 eCash, Scruple L1 On-Chain, WebLN, BYO Lightning QR/Copy/App, and NIP-A3 `payto`) and choose or override their preferred rail at payment time.

### A. Unified 24-Word Post-Quantum BIP-39 Funding Key (`crates/protocol/src/wallet_keys.rs`)
- **Single per-account recovery phrase**: `nostr.blue` stores one **24-word (256-bit) BIP-39 phrase** (`funds_mnemonic`, `FUNDS_SCHEMA_V3 = 3`) in platform secure storage (`src/stores/onboarding.rs`), keeping full backward compatibility for imported legacy 12-word (`FUNDS_SCHEMA_V2`) phrases and remaining completely separate from the user's Nostr identity (`nsec` / NIP-49 `ncryptsec` Cloud Backup). Self-custodial built-in wallets derive deterministically from **non-overlapping paths**:
  - Bitcoin L1 Funding Key Native SegWit v0 (BIP-84 P2WPKH, `bc1q…`): `m/84'/0'/0'/{0|1}/{index}` (no Taproot/BIP-86)
  - Cashu NUT-13 seed: `BIP-39 seed (NUT-13)` (`mnemonic.to_seed("")` — immutable)
  - Cashu NIP-60/61 P2PK receiving key: `m/44'/1237'/17375'/0/0` (immutable)
  - Mostro P2P trade/order keys: `m/44'/1237'/38383'/0/{index}` (immutable)
  - Spark Bitcoin Lightning HD: `m/8797555'/1'/{0'|1'|2'|3'|4'}`
  - Bitcoin Cash L1 HD (BIP-44 P2PKH): `m/44'/145'/0'/{0|1}/{index}`
  - Scruple On-Chain L1 HD (SQIsign): `scruple-hd-v1` (even receive / odd change)
  - Scruple SIP-0002 eCash HD + P2PK: `scruple-ecash-hd-v1` (account 2 P2PK)
- **Recovery key display pattern** (e.g., `GoogleBackupState::ShowRecoveryKey` in `src/components/login_section.rs`): Show NIP-49 `ncryptsec1…` with `CopyButton` and `platform::download::save_file` (cross-platform web/desktop/Android), gate any revealable raw `nsec1…` behind a `use_stale_guard()` 30s auto-hide timer, clear unconfirmed keys synchronously in `use_drop`, and paint a `Working` spinner before running heavy scrypt KDF.
- **Never change or reuse an active derivation path**: New self-custodial rails must claim a distinct non-overlapping domain/SLIP-44 branch in `wallet_keys::derivation_paths` and register a `PaymentRailSpec` entry in `PAYMENT_RAIL_CATALOG`.

### B. Multi-Rail Preferences & Sync (`src/stores/ui/settings_store.rs`)
- `PaymentPreferences` lives inside `AppSettings` and syncs across devices via the encrypted NIP-78 `UserPrefsBlob` (`d`-tag `nostr.blue/prefs`):
  - `enabled: bool` — master opt-in switch (can be turned completely off).
  - `configured: bool` — tracks whether the user has explicitly saved multi-rail selections (unconfigured accounts transparently migrate legacy `payment_method_preference` / connected NWC / funded Cashu state).
  - `enabled_rails: Vec<String>` — open set of stable string rail IDs (`wallet_keys::rail_ids::*`).
  - `spend_priority: Vec<String>` — user-ordered preference list highlighting which enabled rail is selected first.
  - `ask_before_paying: bool` — whether to always confirm/pick a wallet before sending.
  - `display_currency: String` — preferred secondary fiat currency (`USD`, `EUR`, `GBP`, `CAD`, `AUD`, `CHF`, `JPY`, `BRL`, `MXN`) used alongside native listing currencies.
- **Forward-compatible preservation**: Always store rail IDs as strings (`Vec<String>`) and filter by `is_rail_supported_in_build()` only at evaluation/render time — **never** strip disabled-in-this-build rail IDs (e.g., `cashu_direct` or `scruple_ecash` on a `playstore` build) when saving preferences.

### C. Central Coordinator & Modular Rails (`src/services/payments/`)
- **`PaymentAsset` & `WalletPaymentCoordinator` (`src/services/payments/{asset,coordinator,rails/*}.rs`)**:
  - Strictly segregates `PaymentAsset::BtcSats` and `PaymentAsset::ScrupleGrains` — never silently cross-converts assets.
  - `evaluate_available_rails(&PaymentTarget)` dispatches to per-rail modules (`lightning`, `cashu`, `scruple_ecash`, `scruple_onchain`, `payto`, `pay_later`) and returns ordered `AvailableRailOption` entries with `RailReadiness` (`Ready`, `InsufficientBalance`, `NeedsSetup`, `Incompatible`).
  - `pay_via_rail(rail_id, &target, selected_mint)` enforces **strict BOLT11 validation** (`validate_invoice`) for Lightning and dust-floor/address checks for Scruple L1, distinguishing deterministic pre-send failures (`Failed { before_publish: true }`) from uncertain transport states (`Ambiguous`) — **never auto-retry ambiguous payments** and always preserve paid proofs per-merchant.
- **`WalletRailPicker` (`src/components/wallet_selector.rs`)**:
  - Reusable pill/card picker displaying every user-enabled wallet matching the target's `PaymentAsset`, with live balance/readiness badges and quick links to `/settings/payments` or `/wallet` when setup is needed.

### D. Unified Payment Surfaces
1. **Unified Multi-Currency Wallet Hub (`/wallet?:asset&:wallet&:tab&:uri`, FOSS builds only, `crates/wallets-ui/src/routes/wallet_hub/`)**: Custom-header hub featuring Privacy Eye balance masking (`hide_wallet_balances`), Universal QR Scanner (`UniversalWalletQrModal` with animated Cashu UR & BIP-321/CLINK/BOLT12 routing), persistent currency switcher (`Overview` · `Bitcoin` · `Bitcoin Cash` · `Scruple`), grouped Bitcoin sub-switcher (`On-Chain` [Funding Key SegWit ↔ NIP-BC Taproot switcher + 1-click sweep] · `Spark` · `Cashu` · `NWC` · `CLINK` · `Move`), shared `WalletAmountInput`, `WalletContactPicker`, `PreSendReviewModal`, and `TxReceiptSheet`. Legacy standalone paths (`/sparkwallet`, `/cashuwallet`, `/bchwallet`, `/scruplewallet`) permanently redirect to `/wallet` with query parameters preserved.
2. **Payments & Wallets Portal (`/settings/payments`, `src/routes/settings/settings_payments.rs`)**: Dedicated custom-header settings page managing the master toggle, secondary display currency, Quick-Zap presets & default visibility (`Public | Private | Anonymous | NonZap`), NIP-B1 `kind:10058` BOLT12 offers, multi-select rail cards (including FOSS-gated Dual BTC L1, Spark, Cashu, CLINK Debits, BCH, and Scruple), priority ordering (`↑`/`↓`), unified 24-word BIP-39 Funding Key management (`FUNDS_KEY_MODAL_OPEN`), and custom Mempool/Esplora endpoints.
3. **Onboarding Step 3 & Step 5 (`/welcome`, `src/routes/welcome/mod.rs`)**: Lets new accounts opt into payments, pick any combination of rails, connect NWC inline, and back up/import their 24-word BIP-39 Funding Key.
4. **`ZapModal`, Quick-Zap & Inline CLINK Offers (`src/components/zap_modal.rs`, `src/components/rich_content/mod.rs`, `src/components/viewers/profile/header.rs`)**: Surfaces 1-tap Quick-Zap on cards, inline multi-rail Lightning pills (`Auto`, Spark, Cashu Melt, NWC, CLINK Debit, WebLN, QR), **NIP-B1 BOLT12** & **NIP-BC On-Chain BTC** tabs (defaulting to Funding Key SegWit with inline NIP-BC switcher), `NONZAP` mode (default in DMs), BCH and Scruple tabs when supported by the recipient, inline feed `noffer1…` cards via `embed_registry`, and profile `kind:0`/NIP-05 CLINK Offer pay actions.
5. **Marketplace Checkout & Order Settlement (`src/routes/shop/{checkout/,shop_orders.rs,shop_merchant_orders.rs}`)**: Partitions mixed carts strictly by `(merchant_pubkey, PaymentAsset)` and drives checkout, multi-`payment`-tag Kind-16 Type-2 requests, 4-element Kind-17 receipts, and merchant eCash/BCH claim & verification through `WalletRailPicker` + `WalletPaymentCoordinator`.

### E. Build-Variant & Google Play (`playstore`) Isolation
- **Full builds** (`web`, `desktop`, FOSS Android `mobile`): All active rails enabled; `cashu`, `scruple`, `mostro`, `direct_digital_payments`, and `external_payment_uris` ON.
- **Google Play build (`playstore`)**:
  - `cashu` / `cashu_native`, `scruple` / `scruple_native`, `mostro`, `direct_digital_payments`, and `external_payment_uris` are compiled out (`Cargo.toml`, verified by `./scripts/verify-android-variants.sh`).
  - `/settings/payments`, `ZapModal`, and Checkout automatically exclude Cashu/Scruple wallet rails and OS `lightning:`/`bitcoin:`/`cashu:`/`payto:`/`scruple:`/`scash:` URI handoffs (retaining NWC NIP-47 + QR/Copy + NIP-A3 text display + read-only offline Scruple tip/token rendering).
  - Digital marketplace listings remain browseable, with their in-app checkout CTA swapped to **"Message Seller"** (encrypted DM).

### F. Extending the Architecture
See [`docs/guide/payments-and-wallets.md`](guide/payments-and-wallets.md) (§7) for the step-by-step playbook for adding new assets or payment rails.

---

## 13. Marketplace Storefront, Event Markets & Read-Only NIP-15 Conventions

The redesigned `/marketplace` vertical (`src/routes/shop/`, `src/components/shop/`, `src/stores/shop_store/`) aligns with the Section 8 hub standard:

1. **Unified 52px `ShopHeader` & Persistent `CartSheet` (`src/routes/shop/header.rs`)**:
   - Opted into `has_custom_mobile_header` in `src/routes/layout.rs` across hub, storefront, search, events, orders, legacy, and detail routes (composer routes remain in `ComposerShell`).
   - Row 1 holds `MobileMenuAvatarTrigger`, brand link, inline search, `WotTogglePill`, Geohash "Around Me" location selector, persistent slide-over `CartSheet` badge (grouped by merchant), and overflow menu (Orders, Seller Studio, Payments Portal, Legacy NIP-15 Archive). Row 2 holds primary tabs (`Discover`, `Merchants`, `Events`, `Collections`, `My Orders`, `Seller Studio`).
   - Respects Section 5: zero page-level `+` buttons on hub pages (product creation lives in the global `+` keystone).
2. **Listing-Native Primary Currency + Live Secondary FX (`PriceDisplay`, `src/services/payments/btc_price.rs`)**:
   - Every product card, cart line, storefront, and detail view renders the seller's **listing-native currency as primary** (exact sats via `format_sats_exact`, trimmed 8-decimal BTC, `XSL` / `grains` for Scruple listings, 0-decimal JPY/KRW or 2-decimal fiat) paired with a live secondary equivalent for BTC/fiat listings (`≈ 41,200 sats` or `≈ $29.40`). Scruple (`XSL`/`grains`) cart totals and checkout batches stay strictly partitioned from BTC/sats (`CART_TOTAL_GRAINS` vs `CART_TOTAL_SATS`).
3. **Product Families, Storefronts & Mutual-Ack Collections (`crates/protocol/src/nips/nip99_commerce.rs`)**:
   - Variation listings sharing a product family (`product_group` / `group` tag) collapse into one card (`ProductFamilyGroup`) on browse/search grids and render interactive multi-axis pills (`ProductVariationSelector`) on `ShopProductViewer`, authored via the Variation Matrix Builder in `ShopProductForm`.
   - Round-robin merchant diversity (`interleave_by_merchant`) prevents a single merchant from monopolizing the discovery grid.
   - Collections (`30405`) enforce mutual-acknowledgment verification (`verify_collection_products`) separating verified items from unverified references.
4. **Live NIP-17 Commerce Routing & Cross-Platform Persistence**:
   - Kind `16` (Order / Payment Request / Status Update) and Kind `17` (Payment Receipt) rumors unwrapped in `src/stores/social/dms/sync.rs` are intercepted and routed to `shop_store::ingest_unwrapped_commerce_rumor` so commerce traffic syncs live across devices without polluting `/dms`.
   - Orders and cart state persist cross-platform in `src/stores/shop_database.rs` (IndexedDB on web, `platform::storage` on native Desktop/Android).
5. **First-Class Event Markets (`30409` / `3841` / `30410` + NIP-52 Calendar)**:
   - Buyer timeline at `/marketplace/events` and interactive Event Market storefront at `/marketplace/events/:naddr` (also resolved via `AddressViewer` and inline mentions) supporting NIP-52 RSVP (`31925`), occurrence switching (`31922`/`31923`/`31924`), vendor authorization (`3841`), per-occurrence product assignment (`30410`), and zero-shipping in-person Pickup checkout.
6. **Quiet Read-Only NIP-15 Legacy Support (`30017`–`30020`, `1021`/`1022`)**:
   - Pure-Rust read-only parser in `crates/protocol/src/nips/nip15.rs` with lazy on-demand relay fetching in `src/stores/shop_store/nip15.rs`.
   - Never pushed on primary NIP-99 tabs; accessible via a quiet footer/overflow link at `/marketplace/legacy` and `/marketplace/legacy/stall/:naddr`, plus clean read-only rendering whenever `naddr1…` links to kinds `30017`–`30020` appear in notes (`mentions.rs`) or `AddressViewer` — always offering a direct **"Message Seller"** DM fallback (`dms::open_conversation_with`).

---

## 14. Knowledge Base, Protocol Docs & Unified Reader Surfaces (`/nips`, `/wiki`, `/publications`, `/citations`)

Knowledge Base hubs share one editorial reader and composer foundation while intentionally remaining **independent, purpose-built hubs** — never add a forced cross-hub top bar or redundant page-level `+` buttons (creation lives in the global `+` context-aware keystone per Section 5).

### A. Protocol Specs Hub (`/nips`, `crates/knowledge-base/src/routes/nips/`, `crates/protocol/src/nips_registry/`)
- **8-family 165-spec taxonomy**: Filterable directory chips for `All`, `NIPs`, `NBIPs` (*Nostr Blue Improvement Possibilities* — `NBIP-01`..`NBIP-05`), `Community` (14 external community specs incl. CLINK, Encrypted Push, MIP-05, Scruple Tips & Interactive Napplets with local fallback snapshots), `NUTs`, `BUDs` (`01`–`13`), `NKBIPs`, `DIPs`, and `Market`, plus full-text **and event kind-number** search (`SupportedSpec::kinds`).
- **Lifecycle & Implementation Clarity**:
  - Upstream-unrecommended NIPs (`03`, `04`, `06`, `15`, `28`, `31`, `72`, `90`, `96`, `EE`) show a subtle `"Legacy"` pill on cards and a calm replacement callout banner on `NipDetail`; external drafts (`NIP-41`, `NIP-101e`, `NIP-AC`, `NIP-B1`, `NIP-BC`, `NIP-OA`, `Scruple Tips`, `Encrypted Push`) show a `"Draft"` pill.
  - Specs with `nostr.blue`-specific behavior render a dedicated **"How `nostr.blue` implements this"** (`SupportedSpec::impl_notes`) callout card above the synced upstream specification.
  - Bundled specs backed by live Nostr events (`event: Some("naddr1…")`, e.g., NKBIPs and `NBIP-01`) render instantaneously from their local snapshot while exposing a live-event action strip (*"Open Live Event"* / *"Check Relays for Updates"*).
- **Community NIPs Feed & Studio**: Community `kind 30817` tab uses `use_paginated_feed`, `WotTogglePill`, `WotAuthorCue`, and `NoteFollowReportBanner`; `NipDetail` includes `ArticleTocList`, `CommentThreadSection`, zaps, and `Ask AI` (`AiContextKind::Spec`); `/nips/new?:edit` runs inside `ComposerShell` with `LocalDraftStore` + NIP-37 (`31234`) draft sync and structured `k`-tag kind inputs.

### B. Shared Reader Kit & 3-Format Markup (`Djot` / `AsciiDoc` / `Markdown`)
- **Unified `RenderedArticle` pipeline (`crates/protocol/src/parsing/`)**: All reading surfaces share one parser/sanitizer contract across **Djot** (`jotdown 0.10.0`, default for new Wiki pages), **AsciiDoc** (NKBIP-01 publications & legacy wikis), and **Markdown** (NIPs, NIP-23 articles), auto-detected from NKBIP-06 `m` MIME tags (`text/djot`, `text/asciidoc`, `text/markdown`) with content-heuristic fallback.
- **Sanitization & SPA Link Delegation**: Every rendered HTML fragment passes through `ammonia` preserving heading `id`s, footnote `#fn*`/`#en*` anchors, and `data-wikilink`/`data-book-ref`/`data-citation` hooks; container click handlers intercept internal links via Dioxus `Navigator::push` so clicking wikilinks, `#fragment` headings, `book::` references, or spec cross-links never triggers a full-page WASM reload.
- **Shared Reader Controls**: Reuse `ArticleDisplayModal` (with optional `show_reading_flow: true` exposing NBIP-03-synced `Chapters | Continuous` flow for Publications), `ArticleTocList` right-rail outline, `ArticleSelectionToolbar` (NIP-84 highlights + `Ask AI`), `CommentThreadSection`, and cross-platform export menus (`platform::download::save_file` for `.dj`/`.adoc`/`.md`).

### C. Wiki Hub & Direct-to-Best Resolution (`/wiki`, `/wiki/:slug`, `/wiki/new?:edit&:fork&:topic`)
- **Direct-to-best `/wiki/:slug`**: Opening a topic immediately renders the highest-ranked version (WoT trust → kind `10101` curated author → net `+`/`-` reactions → recency, collapsing deferred `a`-tag copies and honoring kind `30819` redirects) instead of blocking behind an author-picker wall, paired with a header **`"N versions · Switch author"`** `Sheet` drawer.
- **View Modes & Provenance**: Header segmented toggle switches **Formatted | Source | Raw JSON**; live `#w` backlinks span both `kind 30818` wikis and `kind 30041` publication sections; Fork/Edit/Defer and Merge Requests (`kind 818` with `"source"` marker) stay strictly NIP-54-compliant.
- **Djot-First Composer (`/wiki/new`)**: Defaults new pages to **Djot** with a `Djot | AsciiDoc` segmented toggle (auto-matching the source format on `?edit=` or `?fork=`), live preview, `WikiLinkPicker` / `CitationPickerModal`, `LocalDraftStore` + NIP-37 drafts, and `NostrPublishOptionsBar`.

### D. Publications, Bookshelf, Embeddings & Citations (`/publications`, `/citations`)
- **Progressive Publication Reader (`PublicationViewer`)**: `fetch_publication_root` paints the cover and TOC immediately while `fetch_sections_batch` hydrates the active chapter and prefetches the next two in parallel. Defaults to **Chapter-by-Chapter** pagination (Prev/Next + collapsible TOC + `SectionOutline`) with an `Aa` toggle to **Continuous Scroll** (`ArticleReaderPrefs.publication_reading_flow`, synced via NBIP-03).
- **Distraction-Free Reading & Discovery**: Comments and highlights collapse behind a 1-tap toggle so long-form books stay calm; honors NKBIP-01 4th-element `event_id` pinning and `auto-update` (`no`/`ask`/`yes`); exposes **NKBIP-04 Bookshelf** (`kind 30045`, `d="my-book-collection"` with NIP-44 private items), **NKBIP-02 Related via Embeddings** (`kind 1987` cosine similarity, auto-hidden when empty), standalone `30041` viewing with reverse `#a` **Containing Publications**, and `/publications/search` returning both `30040` books and `30041` sections for NKBIP-08 `book::` queries.
- **Citations (`/citations`, `CitationViewer`)**: Regular events (`kinds 30–33`) addressed strictly by `nevent1…` (never `naddr`), SVG `CitationTypeIcon` badges (zero raw emojis), full 7-style `[[citation::…]]` macro copy/picker, and click-through minicards from inline prose.

---

## 15. Pinboards Cross-Implementation Framework (NBIP-01)

`nostr.blue` treats **NBIP-01 Pinboards** (`kind 30067` Pinboard Set + `kind 39067` Pin) as a cross-app visual curation fabric rather than an isolated vertical. Verticals integrate Pinboards deliberately according to the curation goal and visual prominence of their content.

### A. Collection Decision Matrix (Pinboards vs. NIP-51 Lists vs. Native Protocol Sets)

Before adding a "Save" or "Collect" surface to any vertical, choose the storage primitive that matches the user's goal:

| Primitive | Event Kinds | Visibility & Collaboration | Use When… |
|---|---|---|---|
| **NBIP-01 Pinboards** | `30067` (board) + `39067` (pin) | Public, shareable, multi-board, multi-kind, optionally `["collaborative"]` | Users visually collect, annotate (`content` notes), mix kinds across verticals, collaborate, or browse spatially/visually (*Cookbooks, Trip Boards, Moodboards, Mixtape Boards, Wishlists, Reading Collections*). |
| **NIP-51 / Encrypted Private Lists** | `10000`, `10003`, `10026`, `30000`–`30030`, or Stealth `30078` | Private/encrypted by default (routed to `10013` Private Outbox) or public shareable feed sets | Users manage personal feeds, mutes, hidden-word sets (`30029`/`10026`), private bookmarks, relay sets, interest bundles, or emoji packs. |
| **Native Protocol Collections** | `34139` (Music Playlists), `30405` (Merchant Collections), `30045` (Bookshelf), `31924` (Calendars) | Domain-strict protocol semantics | The domain requires specialized protocol fields (e.g., track order, mutual merchant acknowledgment, calendar occurrences). Individual items inside these verticals still pin into Pinboards via Tier 1 or Tier 2. |

### B. Three Standardized Integration Tiers

Every vertical in `nostr.blue` implements exactly one of the three tiers below — never fork `PinToBoardModal` or hand-roll custom board-picker modals per vertical.

1. **Tier 1 — Menu-Only Pinning (Universal Baseline)**:
   - Expose `"Pin to Board"` inside `ContentMenu` / `NoteMenu`, passing a populated `PinToBoardRequest` (`reference`, `content_type`, `title`, `image`, `location`, `domain_preset`).
   - Always normalize addressable references to canonical `<kind>:<hex_pubkey>:<d_tag>` before constructing `PinReference::Coordinate` (never pass raw `naddr1…` strings).
   - *Applies to:* Notes, Topics (`1111`), Citations (`30–33`), Code Repositories (`30617`), Calendar Events (`31922`/`31923`), Badges (`30009`), Livestreams (`30311`), Podcasts, Web Bookmarks (`39701`), and Protocol Specs (`30817`).
2. **Tier 2 — First-Class Save Trigger (Visual & Curatable Cards)**:
   - Mount the shared `PinSaveButton` (`PinIcon` from `crates/icons`) on detail action bars and subtle visual card hover overlays.
   - Read saved status in **O(1)** from `USER_PINS_BY_TARGET: GlobalEntityStore<String, Vec<String>>` (hydrated once per signed-in session and cleared in `account_reset.rs`) — never issue per-card relay queries to render a filled pin indicator.
   - Tapping `PinSaveButton` opens the unified `PinToBoardModal`, floating domain-matching boards to the top, supporting quick 1-tap unboarded saves into the user's **Pin Inbox** (zero `A` tags), and allowing inline *"Create New Board"* without leaving the page.
   - *Applies to:* Photos (`20` → Moodboards), Videos (`21`/`22`/`34235`/`34236` → Watchlists / Clips), Articles / Wiki / Publications (`30023`/`30818`/`30040` → Reading Collections), Marketplace Products (`30402` → Wishlists), and Music Tracks (`36787`/`31337` → Mixtape Boards).
3. **Tier 3 — Native Domain Board Surface ("Recipes & Places Pattern")**:
   - Register a typed `BoardDomainPreset` in `crates/protocol/src/pinboards.rs` declaring the domain's canonical topic `t` tag, optional kind affinity `k` tag, section tag presets, default `PinboardViewer` presentation mode, and domain-specific button copy.
   - Mount the shared `DomainBoardsRail` component on the vertical's hub tab (e.g., `Recipes → Cookbooks`, `Places → Trip Boards`) and label the save CTA in domain language (*"Save to Cookbook"*, *"Add to Trip Board"*).
   - Enhance `PinboardViewer` cleanly based on board contents/preset without breaking general Pinboard viewing:
     - **Cookbooks (`t="cookbook"`)**: Dinner dice roll, print/PDF/Markdown export, linked Potluck Calendar events, optional Kitchen Soundtrack playback.
     - **Trip Boards (`t="trip-board"`)**: Bi-directional `Masonry ↔ Map` toggle over the unified map engine, day/category section grouping (`day-1`, `food`, `stays`, `sights`), route polylines & haversine hop distances, local visited checkoffs, and GPX/GeoJSON export.
     - **Moodboards (`t="moodboard"` — Quiet "Feeds-Out" Preset)**: Deliberately omitted from top-level sidebar/header chrome; opens in frameless edge-to-edge visual masonry with a client-side 5-swatch dominant color strip and feeds organically out into `/pinboards`, Profile Showcases, `nostr:naddr` 4-tile quote cards, and a quiet below-the-fold rail on `/photos`.
   - **Media-Aware Auto-Enhancements (Any Board)**: Any `30067` board containing playable audio/video pins (`36787`, `31337`, `21`, `22`, `34236`) automatically surfaces a **"Play Board"** button queuing pins into the persistent bottom media player; any board containing `37515` Places or geo pins automatically unlocks the **`Masonry ↔ Map`** toggle; nested `30067` board pins render as **2×2 mini cover-collage stacks**.

### C. Per-Board Unpin & Collaborative Safety Rules
- **Authoritative Multi-Board Merge**: Additive saves (`PinToBoardModal`) MUST query the local event store plus a bounded relay fetch by `(author, kind=39067, #d)` before unioning `A` tags, failing closed on read error so existing board memberships are never dropped.
- **Per-Board Unpin vs. Global Delete**: Removing a pin from a single board MUST republish `kind 39067` with only that board's `A` tag removed (retaining the pin on its other boards or in Pin Inbox). NIP-09 `kind 5` deletion is reserved exclusively for explicit *"Delete pin everywhere"*.
- **Collaborative Board Filtering**: Every `["collaborative"]` board MUST provide an `Everyone | WoT | Owner` contributor filter toggle (defaulting cleanly to `WoT` when global WoT is active, or `Everyone` with `WotAuthorCue` + `NoteFollowReportBanner` on open discovery).

---

## 16. Blossom Media Vault, Sandboxed NIP-5A/5D Sites & Gamestr Games Hub

### A. Blossom Media Storage (`/blossom`, `SettingsMediaSection`, `/welcome`)
- **Full BUD-01–BUD-13 Support & Local Blossom Cache**: `vendor/nostr-blossom` and `src/stores/media/blossom_store/` implement BUD-01 (`OPTIONS` capability probing, `HEAD` preflight + advisory `Sunset` expiration tracking, `Range`), BUD-02/03 (`kind 10063` priority-ordered server lists), BUD-04 (`PUT /mirror`), BUD-05 (`PUT /media` with optional designated trusted processing server), BUD-06 (`HEAD /upload` preflight), BUD-07 (`402 Payment Required` via `WalletPaymentCoordinator` across Cashu/NWC/WebLN/QR), BUD-08 (`nip94` metadata hydration), BUD-09 (`PUT /report` dual NIP-56 reporting), BUD-10 (`blossom:` URI import/export), BUD-11 (`server`-scoped multi-domain `kind 24242` auth), BUD-12 (NIP-98 fallback), BUD-13 (`PUT /<sha256>` hash-addressed uploads), Blossom HLS `.m3u8` bundle mirroring/guards, and optional Local Blossom Cache (`http://127.0.0.1:24242`) probing.
- **Reusable Primitives**:
  - `BlossomServerManager`: shared across `/blossom`, `SettingsMediaSection`, and `/welcome` Step 5 (supporting live `BLOSSOM_SERVERS` mode and `draft_servers` staged onboarding mode).
  - `BlossomLibraryPicker`: inline picker embedded in media uploaders and composers so users reuse public blobs without re-uploading while registering NIP-92 `imeta` + mirror `fallback` tags.
  - **Deletion Safety**: Before deleting a blob, `find_blob_references()` checks the local event store for referencing notes, articles, profiles, NIP-5A manifests, and parent HLS `.m3u8` playlists; encrypted DM/Marmot blobs are guarded against public mirroring.

### B. First-Class NIP-5A Sites & NIP-5D Napplets (`/sites`, `/sites/open/:address`, `/sites/new`)
- **Inert Preview Cards**: `NsiteCard` and `NsiteAddressCard` NEVER mount iframes or execute guest scripts inline in feeds, profiles, or `AddressViewer` — launching always requires an explicit user tap on **"Open in App"** (`Route::SiteBrowser`).
- **Sandboxed Execution & Verified Offline Cache**:
  - Desktop/Android serve verified blobs via WRY custom protocol (`nsite://<site_key>/...` on Desktop, `https://nsite.localhost/<site_key>/...` on Android); Web serves via Service Worker (`/__nsite__/<site_key>/...`) inside a sandboxed `iframe` without `allow-same-origin`.
  - Every fetched blob is SHA-256 verified against the active manifest before caching or serving, partitioned per account, with explicit offline prefetch and cache eviction controls in `/sites` and `SettingsSitesSection`.
  - Guest `window.nostr` and `window.napplet` calls bridge through zero-interpolation `Eval::send`/`Eval::recv` RPC to a 3-stage `NsiteConsentModal` (auto-allow read-only discovery, per-site persisted grants for signing/encryption, and always-prompt per-payment approval via `WalletPaymentCoordinator`).
- **1-Tap Fast Pass & Sidebar Pinning**: Any site or game napplet can be pinned into `NSITE_PREFS.pinned_sites` and `FastPassPreferencesData` (`"nsite:<kind>:<pubkey>:<d_tag>"`), displaying its verified circular favicon orb with an emerald offline-ready dot in `Fast Pass`, Desktop Sidebar `"Pinned Apps"`, and Tablet `CompactNavRail`.

### C. Gamestr-Aligned `/games` Hub & Modernized `/games/chess`
- **Protocol Scope**: `/games` is decoupled from the `chess` Cargo feature flag and implements NIP-89 (`kind 31990` game listings + `kind 31989` endorsements), Gamestr (`kind 30762`) & NIP-133 (`kind 33334`) high scores with developer-attested verification badges, `#gaming` NIP-53 (`kind 30311`) live streams, `kind 34259` star ratings (`RatingMark::Games`), and NIP-22 (`kind 1111`) comments. NIP-82 software binaries are intentionally excluded until 1.0.0.
- **In-App Play & Fast Pass Integration**: Game listings referencing a NIP-5A/5D manifest provide 1-click **"Play in App"** (launching inside `Route::SiteBrowser`) and 1-click **"Pin to Fast Pass"**.
- **Built-in Jester Chess**: `/games/chess` and `/games/chess/:game_id` use unified `52px` frosted headers, targeted `use_relay_subscription_to` live streaming on `chess_relay_urls()`, `WotTogglePill` filtering, and 3-day opponent abandonment victory claims.

---

## 17. Mostro P2P Exchange (`/mostro`, `/settings/mostro`)

- **Feature & Variant Isolation**: Gated on `#[cfg(feature = "mostro")]` (compiled completely out of `playstore` builds); Cashu escrow/melt rails gate on `#[cfg(feature = "cashu")]` and OS `lightning:` deep links gate on `#[cfg(feature = "external_payment_uris")]`. Zero AI tools inside Mostro order/trade flows.
- **Unified `52px` Frosted Chrome (`MostroHeader`) & Shell Dock Isolation**:
  - Row 1 is a single `52px` sticky frosted bar (`z-30`, `pt-safe-top lg:pt-0`) housing the daemon switcher pill + live `DaemonHealthBadge`, BTC spot pill, unread `BellIcon`, and `PopoverBackdrop` overflow menu — zero redundant page-level `+ Create` button (global `+` keystone owns `CreateAction::P2pOrder`).
  - Row 2 (`Order Book · My Trades · Node Info · Activity · [Solver]`) renders as a scrollable inline `<nav>` offset below `#shell-warning-dock` via `--shell-warning-dock-height` (`mt-[var(--shell-warning-dock-height,0px)] lg:mt-0`) with `overflow-x-clip` on `<main>` so mobile banners never collide with sticky sub-bars.
  - Detail, Trade Workspace, and Solver sub-pages use `MostroHeader` compact back mode; `/mostro/create` mounts inside `ComposerShell`; `/settings/mostro` mounts inside `SettingsShell` (`SettingsCategory::Payments`) using shared `settings_ui` primitives and links to `/mostro/node` for live capabilities, per-relay health, exchange-rate freshness, and portable reputation.
  - Direct `/<naddr>` kind-`38383` NIP-19 links resolve directly inside `Section::Mostro` (`MostroOrderDetail`).
- **Taker-First Order Book, Multi-Daemon Engine & Slide-Over Filters**:
  - Side tabs (`All · Buy BTC · Sell BTC`) and badges reflect taker polarity: maker `Sell` orders render `BUY BTC` in **emerald**, maker `Buy` orders render `SELL BTC` in **amber**, and `destructive` is reserved strictly for errors, disputes, and bond slashes.
  - Quick currency pills + auto-promoted `XSL / BTC` pill, `This Daemon | All Networks` scope toggle, `WotTogglePill` + `WotAuthorCue`, single-currency taker-aligned `MarketDepthChart`, slide-over `Sheet` (`SheetSide::Right`) for advanced filters, and await-before-close `PreTakeReviewModal` with live PoW/send progress.
  - Multi-daemon trade ownership pins each active trade's daemon pubkey and relays (`resolve_daemon_for_trade`) and monitors up to 5 concurrent daemons with a `nostr-sdk` `Monitor`-backed subscription loop and authenticated `kind 30078` `mostro-rates` ingestion.
  - Cloud NIP-78 trade backup stays capped at 50 prioritized trades (active, range-chain, and unpaid-bond-claim first), paired with full local encrypted history, RFC-4180 CSV export, and safe local terminal-history cleanup (`is_safe_to_delete_locally` + `"Clean closed"` `ConfirmModal`).
- **Canonical State Machine, Multi-Rail Wallets, Encrypted Chat & Solver Workbench**:
  - `Trade::next_step(...)` (`crates/mostro/src/next_step.rs`) drives hero guidance on `/mostro/trade/:order_id`, smart default buckets on `/mostro/trades`, header badges, and `MostroUrgentTradeBanner`.
  - `HoldInvoicePanel` routes through `WalletPaymentCoordinator` + `WalletRailPicker` (NWC with auto-refresh, WebLN, Cashu → Lightning melt via `pay_lightning_melt_with_preview` eliminating duplicate melt quotes, and QR/Copy with HTLC compatibility advisories and strict sub-sat rejection) while preserving no-auto-retry `Ambiguous` safety; `ReceiveInvoicePicker` unifies `lud16`, 1-click NWC `make_invoice`, Cashu mint receive, and QR scan.
  - `PayoutProofCard` verifies `SHA-256(preimage) == payment_hash` and satoshi amount match via `nostrblue_mostro::payout_verify::verify_payout_proof`; `ScrupleSettlementPanel` polls `scruple-electrum` on a bounded loop; `EncryptedChat` renders conversational bubbles (`ChatFlavor::{Peer, Solver, Observer}`), bounded concurrent inline attachment previews (`MAX_ATTACHMENT_BYTES = 10 MiB`, safe image MIME allowlist), and 1-click chat-to-payer verification pills.
  - Solver workbench (`/mostro/admin/disputes`, `/mostro/admin/dispute/:dispute_id`, `/mostro/admin/solvers`) runs a pure 7-rule + pre-finalization `OrderInfo` state auditor (`crates/mostro/src/order_info_audit.rs`), refreshes live `OrderInfo` before settling/canceling with satoshi bond stakes, displays formatted `npub`s and mobile `Buyer | Seller | Observer` tabs, and signs/verifies all solver DMs.
  - `MostroSettings.hide_notification_previews` masks fiat amounts, payment methods, and order IDs on OS lock screens while preserving full details inside the encrypted in-app Activity feed (outbound peer-wake URL is opt-in and explicitly documented as outbound-only).

---

## 18. Notifications & Settings Workbench (`/notifications`, `/settings/*`)

### A. Notifications Hub (`/notifications`)
- **Unified `52px` Frosted Header & Zero Raw Emojis**: Opted into `has_custom_mobile_header` in `src/routes/layout.rs`, pairing `MobileMenuAvatarTrigger`, `BellIcon`, live unread pill, `24h | 7d` window toggle, explicit **Mark read** action, SWR `RefreshIcon`, `SettingsIcon` shortcut (`/settings/notifications`), and `PublishQueueIndicator`. All UI chrome uses `crates/icons` SVGs and semantic Tailwind tokens.
- **Frame-0 Local SWR + Live Tail Buffering**: Hydrates cached local database events immediately via `nostr_client::query_db` on mount, reconciles streamed relay pages without wiping painted rows, buffers real-time arrivals from `use_relay_subscription` + `use_pinned_since` into `NewItemsNotice`, recovers pagination failures via `LoadMoreNotice`, and walks up to 3 sparse pages when narrow audience/type filters yield an empty page.
- **Unified Activity Bundling & Type Slicing (`grouping.rs`)**: Combines reactions, reposts, zaps, and `#[cfg(feature = "cashu")]` NIP-61 nutzaps targeting the same post on the same local calendar day into one `UnifiedMultiSetCard` (chunked at 30 actors per card) with a compact clickable `NotificationTargetPreview` instead of nested full `EventCard`s. Type filters slice mixed bundles cleanly via `slice_display_items_by_filter`.
- **Audience Scope, WoT & Anti-Spam Transparency**: Defaults to Unified scope pills (`All | Following | WoT` via `WotTogglePill`, plus `Unread` filter and subtle cross-vertical unread chips), with opt-in Split `Following | Everyone` underline tabs in `/settings/notifications`. Collapses consecutive outside-network runs (`wot_store::group_outside_network_runs`, keeping zaps exempt) and diverts `nostrblue_protocol::anti_spam::classify_spam` untrusted bursts into a collapsible `"Filtered / Potential Spam (N)"` drawer instead of silently dropping events.
- **Interactive Rolling Summary & Pure-SVG Trend Chart (`summary.rs`)**: Clickable `24h | 7d` metric pills toggle matching type filters, paired with a collapsible 7-day pure-SVG engagement/sats bar chart.
- **Encrypted Read State, Privacy Lock & Shared OS Alert Policy**: Stops publishing public plaintext `notifications_checked_at` events; read watermarks sync exclusively inside NIP-44 encrypted `UserPrefsBlob` (`kind 30078`, `d="nostr.blue/prefs"`), preserving legacy read fallback on login. All OS notifications (mentions, replies, zaps incl. NIP-B1 `9736` & NIP-BC `8333`, DMs, MLS groups, NIP-AC calls, calendar reminders, P2P trades) evaluate `nostrblue_protocol::notification_policy::NotificationSuppressionTracker` (enforcing block/mute/word gates, category toggles, WoT/following audience, minimum zap sats, local-clock quiet hours, cold-boot freshness, 30s burst dedup, and lock-screen redaction — automatically stripping DM previews and disabling shade `RemoteInput` whenever Privacy Lock is active). On Android (`mobile_platform`), flavor-isolated push (**UnifiedPush** on FOSS APK, silent-wake **FCM** on Play Store AAB) pairs with hardened `NotificationRelayService` (`WorkManager` catch-up, boot/package-replace recovery, granular channels, and shade `RemoteInput` inline quick-reply).

### B. Settings Master-Detail Workbench & Shared UI Kit (`/settings/*`, `src/components/settings_ui.rs`)
- **Wide Responsive Master-Detail + Single-Mount Guarantee (`SettingsShell`)**: `Section::Settings` and `Section::Relays` are marked wide in `Section::is_wide()`, and all `Section::Settings` routes opt into `has_custom_mobile_header`. Desktop (`>= 1024px`) presents a `max-w-5xl` 2-column workbench with a sticky `248px` left category rail (live badges + active `bg-blue-500/12 text-blue-600` pill) and live cross-category word-prefix search (`catalog.rs`, with `#[cfg(feature = "ai_chat")]` zero-result `QuickAiDrawer` handoff); mobile/tablet (`< 1024px`) collapses to a Categorized Hub + focused sub-pages sharing a single mounted `{children}` slot.
- **Shared Primitives (`src/components/settings_ui.rs`)**: Every settings screen builds on `SettingsPageHeader`, `SettingsSectionCard`, `SettingsNavRow`, `SettingsToggleRow`, `SettingsSegmentedRow`, `SettingsStatusPill`, and `SettingsCountBadge` — zero `bg-white dark:bg-gray-800` cards, zero raw emoji headers.
- **8 Consolidated Categories**:
  1. **Account & Security** (`/settings` desktop default, `/settings/account`): Keys, saved account roster, **Cross-Platform Privacy Lock** (`App`/`Messages`/`Wallet`/`KeyBackup` scopes, inactivity timeout, Android `BiometricPrompt` / PBKDF2 PIN), NIP-13 PoW, Unified BIP-39 Funds Phrase, Cloud Backup, Web Vault.
  2. **Appearance & Navigation** (`/settings/appearance`): Theme, Language/Locale, `+` Create Menu & Sidebar customizers, Default Reactions, Faith & Scripture (`scripture`), Workout Units.
  3. **Notifications & Alerts** (`/settings/notifications`): Feed display, encrypted read sync, device-local OS alerts + permission state + Test Alert, per-category toggles, min zap sats, Quiet Hours (DND), lock-screen privacy, and Android background relay service (`mobile_platform`).
  4. **Payments & Wallets** (`/settings/payments`, `/settings/mostro`): Single consolidated Payments & Wallets portal (removing legacy duplicated NWC/Bitcoin sections from Settings home).
  5. **Web of Trust & Safety** (`/settings/trust`, `/settings/safety`, `/settings/blocklist`, `/settings/muted`): Live 2-hop trust-graph hero + interactive `wot_min_score` slider paired with a pure-SVG 25-bucket score-distribution histogram (`wot_store::trust_graph_summary()`), Brainstorm toggle, NIP-85 providers bridge, 3-state NIP-36 `SensitiveContentPolicy` (`Blur | Show | Hide`), NIP-56 follow-report warnings, anti-spam toggle, and avatar/snippet-enriched blocklist & muted-content screens.
  6. **Relays & Privacy** (`/settings/relays`, `/settings/privacy`): 6-tab relay workbench (`Core (NIP-65 & DM)` · `Discovery & Search` · `Private & Outbox` · `Blocked & Local` · `NIP-42 Auth` · `Live Pool`) + active 3-client **Relay Health Checkup**, NIP-86 Relay Management Admin Console & NIP-43 Membership panel on `/relays/:relay_id`, sticky bottom Unsaved Changes bar (`Discard` / `Publish Relay Lists`), persisted NIP-42 AUTH decision management (`auth_coordinator`), Link Previews, NIP-89 client tag, Story receipts, WebRTC STUN/TURN & TURN-only relay privacy settings, and native SOCKS5h/Tor proxy.
  7. **Media, Sites & Apps** (`/settings/apps`, `/settings/ai`): Blossom storage (`SettingsMediaSection`), Sites sandbox (`SettingsSitesSection`), Maps, AI providers, Nests servers, Code settings.
  8. **Storage, Sync & System** (`/settings/system`, `/settings/downloads`): Modernized `NegentropySyncSection` with manual `"Sync Now"` trigger (`services::sync::trigger_manual_sync()`), Offline Downloads, About & diagnostics, and semantic Danger Zone (`NIP-62` Vanish).

---

## 19. Lazy Vertical Loading Boundary (`LazyVerticalBoundary`)

All 18 progressively split Web WASM vertical chunks (`src/routes/*_split.rs`) mount through the shared `LazyVerticalBoundary` component (`src/components/lazy_vertical.rs`), which compiles to a zero-overhead direct call on native targets and non-split dev builds and renders a unified semantic-token experience on split Web builds:

- **Full-page mode (`compact: false`, default for routes)**: Displays a `max-w-3xl` `role="status"` / `aria-busy="true"` loading header (`"Loading {label}…"` with primary spinner) above a calm `animate-pulse` semantic skeleton (`bg-muted/60 border border-border/50`) matching typical vertical card grids.
- **Compact mode (`compact: true`, for lazy overlays, modals, and drawers)**: Renders an inline compact status pill (`flex items-center gap-2 px-3 py-2 text-xs text-muted-foreground`) without injecting full-page padding into sheets or modals.
- **15-second timeout & offline recovery**: Races `loader.load()` against `platform::timer::sleep_ms(15_000)` using `use_stale_guard()` so aborted or offline chunk fetches transition cleanly into a `bg-card border border-border rounded-xl` error card (`"Couldn't load {label}"`) with a primary **`Retry`** button (triggering a clean page reload because `wasm-split` caches rejected chunk promises per page lifecycle) and a secondary **`Go Back`** button (in full-page mode).
- **Zero flicker on cached chunks**: When `loader.try_call(args)` succeeds synchronously (already fetched in the current session, or non-split/native builds), `LazyVerticalBoundary` returns the vertical immediately without painting a loading frame.







