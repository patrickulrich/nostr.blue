//! Project Board (NIP-34 Status Board + Nostr-Synced Draft NIP-100 Kanban 30301/30302)
//!
//! Switch between the automatic Issues & PRs status board and custom Nostr-synced
//! Kanban boards with board creation, card creation, and column moves syncing item status.
use crate::components::code::{CodeAuthorRow, CodeRepoShell};
use crate::components::icons;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::routes::Route;
use crate::services::git_hosting::kanban::{
    delete_kanban_card, fetch_board_cards, fetch_repo_boards, move_kanban_card,
    publish_kanban_board, publish_kanban_card,
};
use crate::services::git_hosting::relay_routing::repo_relays_for_coordinate;
use crate::services::git_hosting::{fetch_repo_issues, fetch_repo_prs, fetch_repository};
use crate::stores::{auth_store, nostr_client};
use crate::utils::nip34::{
    decode_naddr, Issue, IssueStatus, KanbanBoard, KanbanCard, PullRequest, Repository,
};
use crate::utils::permissions;
use dioxus::prelude::*;

#[derive(Debug, Clone, PartialEq)]
enum BoardItem {
    Issue(Issue),
    PullRequest(PullRequest),
}

impl BoardItem {
    fn status(&self) -> IssueStatus {
        match self {
            Self::Issue(i) => i.status,
            Self::PullRequest(p) => p.status,
        }
    }
    fn title(&self) -> String {
        match self {
            Self::Issue(i) => i.display_title(),
            Self::PullRequest(p) => p.display_title(),
        }
    }
    fn event_id(&self) -> &str {
        match self {
            Self::Issue(i) => &i.event_id,
            Self::PullRequest(p) => &p.event_id,
        }
    }
    fn pubkey(&self) -> &str {
        match self {
            Self::Issue(i) => &i.pubkey,
            Self::PullRequest(p) => &p.pubkey,
        }
    }
    fn created_at(&self) -> u64 {
        match self {
            Self::Issue(i) => i.created_at,
            Self::PullRequest(p) => p.created_at,
        }
    }
    fn is_pr(&self) -> bool {
        matches!(self, Self::PullRequest(_))
    }
    fn kind_u16(&self) -> u16 {
        match self {
            Self::Issue(_) => 1621,
            Self::PullRequest(p) => {
                if p.is_branch_pr() {
                    1618
                } else {
                    1617
                }
            }
        }
    }
    fn detail_route(&self) -> Route {
        Route::AddressViewer {
            address: crate::utils::nips::nip19_urls::note_route_id(self.event_id(), None),
        }
    }
    fn labels(&self) -> &[String] {
        match self {
            Self::Issue(i) => &i.labels,
            Self::PullRequest(p) => &p.labels,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum SelectedBoard {
    StatusAuto,
    Custom(String), // board coordinate `30301:<pk>:<d>`
}

#[component]
pub fn CodeRepoProjects(naddr: String) -> Element {
    let mut items = use_signal(Vec::<BoardItem>::new);
    let mut boards = use_signal(Vec::<KanbanBoard>::new);
    let mut active_board = use_signal(|| SelectedBoard::StatusAuto);
    let mut custom_cards = use_signal(Vec::<KanbanCard>::new);
    let mut cards_loading = use_signal(|| false);
    let mut loading = use_signal(|| true);
    let mut repo = use_signal(|| None::<Repository>);
    let mut fetch_error = use_signal(|| None::<String>);
    let mut action_error = use_signal(|| None::<String>);
    let mut reload_tick = use_signal(|| 0u32);
    let mut show_new_board = use_signal(|| false);
    let mut show_new_card = use_signal(|| false);
    let mut moving_card_id = use_signal(|| None::<String>);

    // New board form state
    let mut new_board_title = use_signal(String::new);
    let mut new_board_desc = use_signal(String::new);
    let mut new_board_cols = use_signal(|| "To Do, In Progress, Review, Done".to_string());
    let mut creating_board = use_signal(|| false);

    // New card form state
    let mut new_card_title = use_signal(String::new);
    let mut new_card_notes = use_signal(String::new);
    let mut new_card_col = use_signal(|| "todo".to_string());
    let mut new_card_linked_id = use_signal(String::new);
    let mut creating_card = use_signal(|| false);

    let stale_gen = use_stale_guard();
    let cards_gen = use_stale_guard();
    let tick = *reload_tick.read();

    // Fetch repo + issues + PRs + custom NIP-100 boards
    use_effect(use_reactive((&naddr, &tick), move |(n, _)| {
        let captured_gen = stale_gen.bump();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        repo.set(None);
        items.set(Vec::new());
        boards.set(Vec::new());
        fetch_error.set(None);
        loading.set(true);
        spawn(async move {
            let mut errors = Vec::new();
            let (repo_result, issues_result, prs_result, boards_result) = futures::join!(
                fetch_repository(&n),
                fetch_repo_issues(&n),
                fetch_repo_prs(&n),
                fetch_repo_boards(&n)
            );
            if stale_gen.current() != captured_gen {
                return;
            }
            match repo_result {
                Ok(r) => repo.set(Some(r)),
                Err(e) => errors.push(format!("Repository: {e}")),
            }
            let mut all_items = Vec::new();
            match issues_result {
                Ok(issues) => all_items.extend(issues.into_iter().map(BoardItem::Issue)),
                Err(e) => errors.push(format!("Issues: {e}")),
            }
            match prs_result {
                Ok(prs) => all_items.extend(prs.into_iter().map(BoardItem::PullRequest)),
                Err(e) => errors.push(format!("PRs: {e}")),
            }
            if let Ok(fetched_boards) = boards_result {
                boards.set(fetched_boards);
            }
            if !errors.is_empty() {
                fetch_error.set(Some(errors.join("; ")));
            }
            items.set(all_items);
            loading.set(false);
        });
    }));

    // Fetch cards whenever a custom NIP-100 board is selected
    let selected_now = active_board.read().clone();
    let naddr_for_cards = naddr.clone();
    use_effect(use_reactive((&selected_now, &tick), move |(sel, _)| {
        let SelectedBoard::Custom(board_coord) = sel else {
            custom_cards.set(Vec::new());
            cards_loading.set(false);
            return;
        };
        let gen_id = cards_gen.bump();
        cards_loading.set(true);
        let n = naddr_for_cards.clone();
        spawn(async move {
            let relays = decode_naddr(&n)
                .map(|c| repo_relays_for_coordinate(&c))
                .unwrap_or_default();
            match fetch_board_cards(&board_coord, &relays).await {
                Ok(cards) => {
                    if cards_gen.current() == gen_id {
                        custom_cards.set(cards);
                    }
                }
                Err(e) => {
                    if cards_gen.current() == gen_id {
                        action_error.set(Some(e));
                    }
                }
            }
            if cards_gen.current() == gen_id {
                cards_loading.set(false);
            }
        });
    }));

    let grouped = use_memo(move || {
        let items_read = items.read();
        let mut draft = Vec::new();
        let mut open = Vec::new();
        let mut applied = Vec::new();
        let mut closed = Vec::new();
        for item in items_read.iter() {
            match item.status() {
                IssueStatus::Draft => draft.push(item.clone()),
                IssueStatus::Open => open.push(item.clone()),
                IssueStatus::Applied => applied.push(item.clone()),
                IssueStatus::Closed => closed.push(item.clone()),
            }
        }
        (draft, open, applied, closed)
    });

    let auth = auth_store::AUTH_STATE.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let user_pubkey = auth.pubkey.clone().unwrap_or_default();
    let can_write = auth.is_authenticated && has_signer;
    let repo_opt = repo.read().clone();
    let is_owner = repo_opt
        .as_ref()
        .is_some_and(|r| permissions::is_owner(&user_pubkey, r));
    let can_manage_boards = can_write
        && repo_opt
            .as_ref()
            .is_some_and(|r| permissions::is_maintainer(&user_pubkey, r));

    let grouped_read = grouped.read();
    let (ref draft, ref open, ref applied, ref closed) = *grouped_read;
    let all_empty = draft.is_empty() && open.is_empty() && applied.is_empty() && closed.is_empty();

    let current_custom_board: Option<KanbanBoard> = match &*active_board.read() {
        SelectedBoard::Custom(coord) => boards
            .read()
            .iter()
            .find(|b| b.coordinate() == *coord)
            .cloned(),
        SelectedBoard::StatusAuto => None,
    };

    let trailing = can_manage_boards.then(|| {
        rsx! {
            button {
                r#type: "button",
                class: "px-3 py-1.5 text-xs font-semibold bg-primary text-primary-foreground rounded-full hover:bg-primary/90 transition inline-flex items-center gap-1 cursor-pointer",
                onclick: move |_| show_new_board.toggle(),
                icons::PlusIcon { class: "w-3.5 h-3.5".to_string() }
                "New Board"
            }
        }
    });

    let naddr_create_board = naddr.clone();
    let naddr_create_card = naddr.clone();

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Project Boards".to_string(),
            subtitle: repo_opt.as_ref().map(|r| r.display_name().to_string()),
            title_icon: Some(rsx! { icons::KanbanIcon { class: "w-4 h-4".to_string() } }),
            active_tab: Some("projects".to_string()),
            is_owner,
            issue_count: repo_opt.as_ref().map(|r| r.issue_count),
            pr_count: repo_opt.as_ref().map(|r| r.pr_count),
            trailing,

            div { class: "space-y-4",
                // Board switcher strip (Auto Status Board + Custom NIP-100 Boards)
                div { class: "flex items-center gap-2 overflow-x-auto scrollbar-none pb-1",
                    button {
                        r#type: "button",
                        class: if *active_board.read() == SelectedBoard::StatusAuto {
                            "px-3 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground shrink-0 cursor-pointer"
                        } else {
                            "px-3 py-1.5 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                        },
                        onclick: move |_| {
                            show_new_card.set(false);
                            active_board.set(SelectedBoard::StatusAuto);
                        },
                        "Status Board (Issues & PRs)"
                    }
                    for board in boards.read().iter() {
                        {
                            let coord = board.coordinate();
                            let is_sel = *active_board.read() == SelectedBoard::Custom(coord.clone());
                            let first_col = board
                                .columns
                                .first()
                                .map(|(id, _)| id.clone())
                                .unwrap_or_else(|| "todo".to_string());
                            rsx! {
                                button {
                                    key: "{coord}",
                                    r#type: "button",
                                    class: if is_sel {
                                        "px-3 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground shrink-0 cursor-pointer"
                                    } else {
                                        "px-3 py-1.5 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:text-foreground shrink-0 cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        show_new_card.set(false);
                                        new_card_col.set(first_col.clone());
                                        active_board.set(SelectedBoard::Custom(coord.clone()));
                                    },
                                    "{board.title}"
                                }
                            }
                        }
                    }
                }

                if let Some(ref err) = *action_error.read() {
                    div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-xl text-xs text-destructive",
                        "{err}"
                    }
                }

                // Create custom NIP-100 Board form
                if *show_new_board.read() && can_manage_boards {
                    div { class: "rounded-2xl bg-card border border-primary/30 p-4 space-y-3",
                        div { class: "flex items-center justify-between",
                            h3 { class: "text-sm font-semibold", "Create Nostr Kanban Board (Kind 30301)" }
                            button {
                                r#type: "button",
                                class: "text-xs text-muted-foreground hover:text-foreground cursor-pointer",
                                onclick: move |_| show_new_board.set(false),
                                "Cancel"
                            }
                        }
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            input {
                                class: "px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                r#type: "text",
                                placeholder: "Board title (e.g., Roadmap v1.0)",
                                value: "{new_board_title}",
                                oninput: move |e| new_board_title.set(e.value()),
                            }
                            input {
                                class: "px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                r#type: "text",
                                placeholder: "Columns (comma-separated)",
                                value: "{new_board_cols}",
                                oninput: move |e| new_board_cols.set(e.value()),
                            }
                        }
                        input {
                            class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm",
                            r#type: "text",
                            placeholder: "Description (optional)",
                            value: "{new_board_desc}",
                            oninput: move |e| new_board_desc.set(e.value()),
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-xs font-semibold rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                            disabled: *creating_board.read() || new_board_title.read().trim().is_empty(),
                            onclick: move |_| {
                                let title = new_board_title.read().trim().to_string();
                                let desc = new_board_desc.read().trim().to_string();
                                let cols_raw = new_board_cols.read().clone();
                                let n = naddr_create_board.clone();
                                creating_board.set(true);
                                action_error.set(None);
                                spawn(async move {
                                    let coord = match decode_naddr(&n) {
                                        Ok(c) => c,
                                        Err(e) => {
                                            action_error.set(Some(e.to_string()));
                                            creating_board.set(false);
                                            return;
                                        }
                                    };
                                    let cols: Vec<(String, String)> = cols_raw
                                        .split(',')
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                        .map(|lbl| {
                                            let id = lbl
                                                .to_lowercase()
                                                .chars()
                                                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                                                .collect::<String>();
                                            (id, lbl.to_string())
                                        })
                                        .collect();
                                    let cols = if cols.is_empty() {
                                        vec![
                                            ("todo".to_string(), "To Do".to_string()),
                                            ("in_progress".to_string(), "In Progress".to_string()),
                                            ("done".to_string(), "Done".to_string()),
                                        ]
                                    } else {
                                        cols
                                    };
                                    let d_tag = format!(
                                        "{}-{}",
                                        title
                                            .to_lowercase()
                                            .chars()
                                            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                                            .collect::<String>()
                                            .trim_matches('-'),
                                        crate::platform::timestamp::now_secs() % 10000
                                    );
                                    let desc_opt = (!desc.is_empty()).then_some(desc.as_str());
                                    match publish_kanban_board(&coord, &d_tag, &title, desc_opt, &cols).await {
                                        Ok(board) => {
                                            let b_coord = board.coordinate();
                                            let first_col = board
                                                .columns
                                                .first()
                                                .map(|(id, _)| id.clone())
                                                .unwrap_or_else(|| "todo".to_string());
                                            boards.write().insert(0, board);
                                            new_board_title.set(String::new());
                                            new_board_desc.set(String::new());
                                            show_new_board.set(false);
                                            new_card_col.set(first_col);
                                            active_board.set(SelectedBoard::Custom(b_coord));
                                        }
                                        Err(e) => action_error.set(Some(e)),
                                    }
                                    creating_board.set(false);
                                });
                            },
                            if *creating_board.read() { "Creating…" } else { "Publish Board" }
                        }
                    }
                }

                if *loading.read() {
                    LoadingSkeleton {}
                } else if let Some(board) = current_custom_board {
                    // Custom NIP-100 Kanban board view
                    div { class: "space-y-4",
                        div { class: "flex items-center justify-between gap-3 flex-wrap",
                            div {
                                h2 { class: "text-base font-semibold text-foreground", "{board.title}" }
                                if let Some(ref d) = board.description {
                                    p { class: "text-xs text-muted-foreground mt-0.5", "{d}" }
                                }
                            }
                            if can_write {
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border bg-card hover:bg-accent transition inline-flex items-center gap-1 cursor-pointer",
                                    onclick: move |_| show_new_card.toggle(),
                                    icons::PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Add Card"
                                }
                            }
                        }

                        if *show_new_card.read() && can_write {
                            div { class: "rounded-2xl bg-card border border-border p-4 space-y-3",
                                h4 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                    "New Card (Kind 30302)"
                                }
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                                    input {
                                        class: "px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        r#type: "text",
                                        placeholder: "Card title",
                                        value: "{new_card_title}",
                                        oninput: move |e| new_card_title.set(e.value()),
                                    }
                                    select {
                                        class: "px-3 py-2 bg-background border border-border rounded-xl text-sm",
                                        value: "{new_card_col}",
                                        onchange: move |e| new_card_col.set(e.value()),
                                        for (col_id, col_title) in board.columns.iter() {
                                            option { key: "{col_id}", value: "{col_id}", "{col_title}" }
                                        }
                                    }
                                }
                                if !items.read().is_empty() {
                                    select {
                                        class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-xs",
                                        value: "{new_card_linked_id}",
                                        onchange: move |e| {
                                            let val = e.value();
                                            if new_card_title.peek().trim().is_empty()
                                                && let Some(item) = items.read().iter().find(|it| it.event_id() == val)
                                            {
                                                new_card_title.set(item.title());
                                            }
                                            new_card_linked_id.set(val);
                                        },
                                        option { value: "", "Optional: Link an Issue or PR (syncs status on move)" }
                                        for it in items.read().iter() {
                                            option { key: "{it.event_id()}", value: "{it.event_id()}",
                                                {format!("[{}] {}", if it.is_pr() { "PR" } else { "Issue" }, it.title())}
                                            }
                                        }
                                    }
                                }
                                textarea {
                                    class: "w-full px-3 py-2 bg-background border border-border rounded-xl text-sm resize-none",
                                    rows: 2,
                                    placeholder: "Notes (optional)",
                                    value: "{new_card_notes}",
                                    oninput: move |e| new_card_notes.set(e.value()),
                                }
                                div { class: "flex gap-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3.5 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                        disabled: *creating_card.read() || new_card_title.read().trim().is_empty(),
                                        onclick: {
                                            let board_coord = board.coordinate();
                                            let n = naddr_create_card.clone();
                                            move |_| {
                                                let title = new_card_title.read().trim().to_string();
                                                let notes = new_card_notes.read().clone();
                                                let col_id = new_card_col.read().clone();
                                                let linked = new_card_linked_id.read().clone();
                                                let linked_kind = items
                                                    .read()
                                                    .iter()
                                                    .find(|it| it.event_id() == linked)
                                                    .map(|it| it.kind_u16());
                                                let rank = custom_cards.read().len() as u32 + 1;
                                                let board_coord = board_coord.clone();
                                                let n = n.clone();
                                                creating_card.set(true);
                                                action_error.set(None);
                                                spawn(async move {
                                                    let coord = match decode_naddr(&n) {
                                                        Ok(c) => c,
                                                        Err(e) => {
                                                            action_error.set(Some(e.to_string()));
                                                            creating_card.set(false);
                                                            return;
                                                        }
                                                    };
                                                    let d_tag = format!("card-{}", crate::platform::timestamp::now_millis());
                                                    let linked_opt = (!linked.is_empty()).then_some(linked.as_str());
                                                    match publish_kanban_card(
                                                        &coord,
                                                        &board_coord,
                                                        &d_tag,
                                                        &title,
                                                        &notes,
                                                        &col_id,
                                                        rank,
                                                        linked_opt,
                                                        linked_kind,
                                                    )
                                                    .await
                                                    {
                                                        Ok(card) => {
                                                            custom_cards.write().push(card);
                                                            new_card_title.set(String::new());
                                                            new_card_notes.set(String::new());
                                                            new_card_linked_id.set(String::new());
                                                            show_new_card.set(false);
                                                        }
                                                        Err(e) => action_error.set(Some(e)),
                                                    }
                                                    creating_card.set(false);
                                                });
                                            }
                                        },
                                        if *creating_card.read() { "Adding…" } else { "Add Card" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 text-xs rounded-lg border border-border hover:bg-accent cursor-pointer",
                                        onclick: move |_| show_new_card.set(false),
                                        "Cancel"
                                    }
                                }
                            }
                        }

                        if *cards_loading.read() {
                            LoadingSkeleton {}
                        } else {
                            div { class: "flex gap-4 overflow-x-auto pb-4 scrollbar-styled",
                                for (col_idx, (col_id, col_title)) in board.columns.iter().enumerate() {
                                    {
                                        let col_cards: Vec<KanbanCard> = custom_cards
                                            .read()
                                            .iter()
                                            .filter(|c| c.column_id.eq_ignore_ascii_case(col_id))
                                            .cloned()
                                            .collect();
                                        let prev_col = col_idx.checked_sub(1).and_then(|i| board.columns.get(i)).map(|(id, _)| id.clone());
                                        let next_col = board.columns.get(col_idx + 1).map(|(id, _)| id.clone());
                                        rsx! {
                                            div {
                                                key: "{col_id}",
                                                class: "min-w-72 w-72 shrink-0 bg-muted/35 border border-border/60 rounded-2xl flex flex-col",
                                                div { class: "flex items-center gap-2 p-3 border-b border-border/60",
                                                    span { class: "font-semibold text-sm truncate", "{col_title}" }
                                                    span { class: "ml-auto px-2 py-0.5 text-xs rounded-full bg-muted text-muted-foreground tabular-nums",
                                                        "{col_cards.len()}"
                                                    }
                                                }
                                                div { class: "p-2.5 space-y-2.5 max-h-[68vh] overflow-y-auto scrollbar-styled",
                                                    if col_cards.is_empty() {
                                                        p { class: "text-center py-6 text-xs text-muted-foreground", "No cards" }
                                                    } else {
                                                        for card in col_cards {
                                                            {
                                                                let card_for_prev = card.clone();
                                                                let card_for_next = card.clone();
                                                                let card_for_del = card.clone();
                                                                let is_busy = moving_card_id.read().as_deref() == Some(&card.event_id);
                                                                let n_prev = naddr.clone();
                                                                let n_next = naddr.clone();
                                                                let n_del = naddr.clone();
                                                                let p_col = prev_col.clone();
                                                                let nx_col = next_col.clone();
                                                                rsx! {
                                                                    div {
                                                                        key: "{card.d_tag}",
                                                                        class: "rounded-xl bg-card border border-border/60 p-3 space-y-2 shadow-xs",
                                                                        div { class: "flex items-start justify-between gap-2",
                                                                            if let Some(ref tid) = card.tracked_event_id {
                                                                                Link {
                                                                                    to: Route::AddressViewer {
                                                                                        address: crate::utils::nips::nip19_urls::note_route_id(tid, None),
                                                                                    },
                                                                                    class: "text-sm font-medium text-foreground hover:text-primary hover:underline line-clamp-2",
                                                                                    "{card.title}"
                                                                                }
                                                                            } else {
                                                                                p { class: "text-sm font-medium text-foreground line-clamp-2", "{card.title}" }
                                                                            }
                                                                            if can_write && (card.pubkey.eq_ignore_ascii_case(&user_pubkey) || is_owner) {
                                                                                button {
                                                                                    r#type: "button",
                                                                                    class: "p-1 text-muted-foreground hover:text-destructive rounded cursor-pointer shrink-0",
                                                                                    aria_label: "Delete card",
                                                                                    disabled: is_busy,
                                                                                    onclick: move |_| {
                                                                                        let c = card_for_del.clone();
                                                                                        let n = n_del.clone();
                                                                                        moving_card_id.set(Some(c.event_id.clone()));
                                                                                        spawn(async move {
                                                                                            if let Ok(coord) = decode_naddr(&n) {
                                                                                                match delete_kanban_card(&coord, &c).await {
                                                                                                    Ok(()) => custom_cards.write().retain(|x| x.d_tag != c.d_tag),
                                                                                                    Err(e) => action_error.set(Some(e)),
                                                                                                }
                                                                                            }
                                                                                            moving_card_id.set(None);
                                                                                        });
                                                                                    },
                                                                                    icons::CloseIcon { class: "w-3.5 h-3.5".to_string() }
                                                                                }
                                                                            }
                                                                        }
                                                                        if !card.content.trim().is_empty() {
                                                                            p { class: "text-xs text-muted-foreground line-clamp-3", "{card.content}" }
                                                                        }
                                                                        div { class: "flex items-center justify-between gap-2 pt-1",
                                                                            CodeAuthorRow {
                                                                                pubkey: card.pubkey.clone(),
                                                                                avatar_class: "w-4 h-4".to_string(),
                                                                                link_to_profile: false,
                                                                            }
                                                                            if can_write {
                                                                                div { class: "flex items-center gap-1 shrink-0",
                                                                                    if let Some(target_prev) = p_col {
                                                                                        button {
                                                                                            r#type: "button",
                                                                                            class: "px-1.5 py-0.5 text-[11px] rounded border border-border hover:bg-accent disabled:opacity-40 cursor-pointer",
                                                                                            title: "Move left",
                                                                                            disabled: is_busy,
                                                                                            onclick: move |_| {
                                                                                                let c = card_for_prev.clone();
                                                                                                let target = target_prev.clone();
                                                                                                let n = n_prev.clone();
                                                                                                moving_card_id.set(Some(c.event_id.clone()));
                                                                                                spawn(async move {
                                                                                                    if let Ok(coord) = decode_naddr(&n) {
                                                                                                        match move_kanban_card(&coord, &c, &target, c.rank, true).await {
                                                                                                            Ok(updated) => {
                                                                                                                let mut list = custom_cards.write();
                                                                                                                if let Some(slot) = list.iter_mut().find(|x| x.d_tag == updated.d_tag) {
                                                                                                                    *slot = updated;
                                                                                                                }
                                                                                                            }
                                                                                                            Err(e) => action_error.set(Some(e)),
                                                                                                        }
                                                                                                    }
                                                                                                    moving_card_id.set(None);
                                                                                                });
                                                                                            },
                                                                                            "←"
                                                                                        }
                                                                                    }
                                                                                    if let Some(target_next) = nx_col {
                                                                                        button {
                                                                                            r#type: "button",
                                                                                            class: "px-1.5 py-0.5 text-[11px] rounded border border-border hover:bg-accent disabled:opacity-40 cursor-pointer",
                                                                                            title: "Move right",
                                                                                            disabled: is_busy,
                                                                                            onclick: move |_| {
                                                                                                let c = card_for_next.clone();
                                                                                                let target = target_next.clone();
                                                                                                let n = n_next.clone();
                                                                                                moving_card_id.set(Some(c.event_id.clone()));
                                                                                                spawn(async move {
                                                                                                    if let Ok(coord) = decode_naddr(&n) {
                                                                                                        match move_kanban_card(&coord, &c, &target, c.rank, true).await {
                                                                                                            Ok(updated) => {
                                                                                                                let mut list = custom_cards.write();
                                                                                                                if let Some(slot) = list.iter_mut().find(|x| x.d_tag == updated.d_tag) {
                                                                                                                    *slot = updated;
                                                                                                                }
                                                                                                            }
                                                                                                            Err(e) => action_error.set(Some(e)),
                                                                                                        }
                                                                                                    }
                                                                                                    moving_card_id.set(None);
                                                                                                });
                                                                                            },
                                                                                            "→"
                                                                                        }
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else {
                    // Default Auto Status Board (Issues & PRs by NIP-34 status)
                    if let Some(ref err) = *fetch_error.read() {
                        if all_empty {
                            div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                                icons::InfoCircleIcon { class: "w-10 h-10 mx-auto text-destructive".to_string() }
                                h3 { class: "font-semibold text-base", "Failed to load project board" }
                                p { class: "text-muted-foreground text-sm", "{err}" }
                                button {
                                    r#type: "button",
                                    class: "px-4 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground cursor-pointer",
                                    onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                                    "Retry"
                                }
                            }
                        } else {
                            div { class: "p-3 bg-destructive/10 border border-destructive/20 rounded-xl text-xs text-destructive",
                                "{err}"
                            }
                        }
                    }
                    if all_empty && fetch_error.read().is_none() {
                        EmptyBoard {}
                    } else if !all_empty {
                        div { class: "flex gap-4 overflow-x-auto pb-4 scrollbar-styled",
                            BoardColumn { title: "Draft", color: "bg-amber-500", count: draft.len(), items: draft.clone() }
                            BoardColumn { title: "Open", color: "bg-emerald-500", count: open.len(), items: open.clone() }
                            BoardColumn { title: "Applied", color: "bg-purple-500", count: applied.len(), items: applied.clone() }
                            BoardColumn { title: "Closed", color: "bg-destructive", count: closed.len(), items: closed.clone() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn BoardColumn(
    title: &'static str,
    color: &'static str,
    count: usize,
    items: Vec<BoardItem>,
) -> Element {
    rsx! {
        div { class: "min-w-72 w-72 shrink-0 bg-muted/35 border border-border/60 rounded-2xl",
            div { class: "flex items-center gap-2 p-3 border-b border-border/60",
                span { class: "w-2.5 h-2.5 rounded-full {color}" }
                span { class: "font-semibold text-sm", "{title}" }
                span { class: "ml-auto px-2 py-0.5 text-xs rounded-full bg-muted text-muted-foreground tabular-nums",
                    "{count}"
                }
            }
            div { class: "p-2.5 space-y-2.5 max-h-[70vh] overflow-y-auto scrollbar-styled",
                if items.is_empty() {
                    div { class: "text-center py-8 text-xs text-muted-foreground", "No items" }
                } else {
                    for item in items.iter() {
                        BoardCard { key: "{item.event_id()}", item: item.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn BoardCard(item: BoardItem) -> Element {
    rsx! {
        Link {
            to: item.detail_route(),
            class: "block rounded-xl bg-card border border-border/60 p-3.5 hover:border-primary/40 hover:bg-accent/30 transition shadow-xs",
            div { class: "font-medium text-sm mb-2 line-clamp-2 text-foreground", "{item.title()}" }
            if !item.labels().is_empty() {
                div { class: "flex flex-wrap gap-1 mb-2.5",
                    for label in item.labels().iter().take(3) {
                        span {
                            key: "{label}",
                            class: "px-2 py-0.5 text-[11px] rounded-full bg-primary/10 text-primary border border-primary/20",
                            "{label}"
                        }
                    }
                }
            }
            div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground",
                if item.is_pr() {
                    span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-purple-500/10 text-purple-600 dark:text-purple-400 shrink-0",
                        icons::PullRequestIcon { class: "w-3 h-3".to_string() }
                        "PR"
                    }
                } else {
                    span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 shrink-0",
                        icons::IssueIcon { class: "w-3 h-3".to_string() }
                        "Issue"
                    }
                }
                CodeAuthorRow {
                    pubkey: item.pubkey().to_string(),
                    timestamp: Some(item.created_at()),
                    avatar_class: "w-4 h-4".to_string(),
                    link_to_profile: false,
                }
            }
        }
    }
}

#[component]
fn EmptyBoard() -> Element {
    rsx! {
        div { class: "nb-orb-surface rounded-2xl border border-border/60 text-center py-12 space-y-3",
            div { class: "w-14 h-14 mx-auto rounded-full bg-muted flex items-center justify-center",
                icons::KanbanIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-base", "No Items Yet" }
            p { class: "text-muted-foreground text-sm",
                "Open issues or pull requests, or create a custom NIP-100 Kanban board above."
            }
        }
    }
}

#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "flex gap-4 overflow-x-auto pb-4 animate-pulse",
            for i in 0..4 {
                div { key: "{i}", class: "min-w-72 shrink-0 bg-muted/35 rounded-2xl border border-border/50",
                    div { class: "p-3 border-b border-border/50",
                        div { class: "h-4 bg-muted rounded w-20" }
                    }
                    div { class: "p-2.5 space-y-2.5",
                        for j in 0..3 {
                            div { key: "{j}", class: "bg-card border border-border/50 rounded-xl p-3 space-y-2",
                                div { class: "h-4 bg-muted rounded w-3/4" }
                                div { class: "h-3 bg-muted rounded w-1/2" }
                            }
                        }
                    }
                }
            }
        }
    }
}
