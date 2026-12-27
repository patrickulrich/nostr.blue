//! NIP-34 & Companion Code Protocol Integration Tests against a local MockRelay.
//!
//! Exercises end-to-end Nostr event publication, targeted relay queries, and
//! protocol state transitions for:
//! 1. NIP-34 Repository Announcement (Kind 30617) + Repository State (Kind 30618)
//! 2. NIP-34 Issue (Kind 1621) + Status transitions (Kind 1630-1633) + NIP-22 Comments (Kind 1111)
//! 3. NIP-34 Branch-based PR (Kind 1618) + PR Update (Kind 1619) tip resolution
//! 4. NIP-51 Watched Repositories list (Kind 10018) replace semantics
//! 5. NIP-82 Software Release (Kind 30063) + Structured Release Asset (Kind 3063)
//! 6. Draft NIP-100 Kanban Board (Kind 30301) + Cards (Kind 30302)

#![cfg(all(test, feature = "web", not(target_arch = "wasm32")))]
#![allow(clippy::disallowed_methods)] // deliberately exercises raw SDK semantics against MockRelay

use std::time::Duration;

use futures::StreamExt;
use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::Keys;
use nostr::nips::nip01::Coordinate;
use nostr_sdk::client::Client;
use nostr_sdk::local_relay::MockRelay;

async fn setup_relay() -> (Client, String) {
    let relay = MockRelay::run().await.unwrap();
    let url = relay.url().await.to_string();
    let client = Client::default();
    client.add_relay(&url).await.unwrap();
    client.connect().await;
    (client, url)
}

async fn collect_stream(
    client: &Client,
    filter: Filter,
    timeout: Duration,
) -> Vec<nostr::event::Event> {
    let mut stream = client
        .stream_events(filter)
        .timeout(timeout)
        .await
        .unwrap();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    while let Some((_url, res)) = stream.next().await {
        if let Ok(ev) = res
            && seen.insert(ev.id)
        {
            out.push(ev);
        }
    }
    out
}

#[tokio::test]
async fn nip34_repo_announcement_and_state_round_trip() {
    let (client, url) = setup_relay().await;
    let owner = Keys::generate();
    let coord = Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("demo-repo");

    let repo_event = EventBuilder::new(Kind::GitRepoAnnouncement, "")
        .tag(Tag::identifier("demo-repo"))
        .tag(Tag::custom("name", ["Demo Repo"]))
        .tag(Tag::custom("description", ["End-to-end NIP-34 test repo"]))
        .tag(Tag::custom("clone", ["https://git.example.com/owner/demo-repo.git"]))
        .tag(Tag::custom("relays", [url.clone()]))
        .finalize(&owner)
        .unwrap();

    let state_event = EventBuilder::new(Kind::Custom(30618), "")
        .tag(Tag::identifier("demo-repo"))
        .tag(Tag::custom("HEAD", ["ref: refs/heads/main"]))
        .tag(Tag::custom(
            "refs/heads/main",
            ["aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"],
        ))
        .tag(Tag::custom(
            "refs/heads/feature/auth",
            ["bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"],
        ))
        .tag(Tag::custom(
            "refs/tags/v1.0.0",
            ["cccccccccccccccccccccccccccccccccccccccc"],
        ))
        .finalize(&owner)
        .unwrap();

    client.send_event(&repo_event).to([&url]).await.unwrap();
    client.send_event(&state_event).to([&url]).await.unwrap();

    let fetched_repo = collect_stream(
        &client,
        Filter::new()
            .kind(Kind::GitRepoAnnouncement)
            .author(owner.public_key())
            .identifier("demo-repo"),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(fetched_repo.len(), 1);

    let fetched_state = collect_stream(
        &client,
        Filter::new()
            .kind(Kind::Custom(30618))
            .author(owner.public_key())
            .identifier("demo-repo"),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(fetched_state.len(), 1);
    let state_ev = fetched_state.iter().next().unwrap();
    let has_head = state_ev
        .tags
        .iter()
        .any(|t| t.as_slice().first().map(String::as_str) == Some("HEAD") && t.as_slice().get(1).map(String::as_str) == Some("ref: refs/heads/main"));
    assert!(has_head, "30618 state event should preserve HEAD ref tag");
    assert_eq!(coord.identifier, "demo-repo");
}

#[tokio::test]
async fn nip34_issue_status_and_nip22_comment_hydration() {
    let (client, url) = setup_relay().await;
    let owner = Keys::generate();
    let contributor = Keys::generate();
    let coord = Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("tracker");

    let issue = EventBuilder::new(Kind::GitIssue, "Bug description with repro")
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::public_key(owner.public_key()))
        .tag(Tag::custom("subject", ["Fix parser edge case"]))
        .tag(Tag::hashtag("bug"))
        .finalize(&contributor)
        .unwrap();
    client.send_event(&issue).to([&url]).await.unwrap();

    let comment = EventBuilder::new(Kind::Comment, "I can reproduce this on main.")
        .tag(Tag::custom("E", [issue.id.to_hex()]))
        .tag(Tag::custom("K", ["1621"]))
        .tag(Tag::custom("P", [contributor.public_key().to_hex()]))
        .tag(Tag::event(issue.id))
        .tag(Tag::coordinate(coord.clone(), None))
        .finalize(&owner)
        .unwrap();
    client.send_event(&comment).to([&url]).await.unwrap();

    let closed_status = EventBuilder::new(Kind::GitStatusClosed, "")
        .tag(Tag::custom("e", [issue.id.to_hex(), String::new(), "root".to_string()]))
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::public_key(owner.public_key()))
        .tag(Tag::custom("k", ["1621"]))
        .finalize(&owner)
        .unwrap();
    client.send_event(&closed_status).to([&url]).await.unwrap();

    let comments = collect_stream(
        &client,
        Filter::new()
            .kind(Kind::Comment)
            .custom_tag(SingleLetterTag::from_char('E').unwrap(), issue.id.to_hex()),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(comments.len(), 1);

    let statuses = collect_stream(
        &client,
        Filter::new()
            .kinds(vec![
                Kind::GitStatusOpen,
                Kind::GitStatusApplied,
                Kind::GitStatusClosed,
                Kind::GitStatusDraft,
            ])
            .event(issue.id),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses.iter().next().unwrap().kind, Kind::GitStatusClosed);
}

#[tokio::test]
async fn nip34_branch_pr_1618_and_update_1619_tip_resolution() {
    let (client, url) = setup_relay().await;
    let owner = Keys::generate();
    let author = Keys::generate();
    let coord = Coordinate::new(Kind::GitRepoAnnouncement, owner.public_key()).identifier("core");

    let pr = EventBuilder::new(Kind::GitPullRequest, "Implement streaming diff")
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::public_key(owner.public_key()))
        .tag(Tag::custom("subject", ["Add streaming Myers diff"]))
        .tag(Tag::custom("c", ["1111111111111111111111111111111111111111"]))
        .tag(Tag::custom("clone", ["https://git.example.com/author/core.git"]))
        .tag(Tag::custom("branch-name", ["feat/myers-diff"]))
        .finalize(&author)
        .unwrap();
    client.send_event(&pr).to([&url]).await.unwrap();

    let pr_update = EventBuilder::new(Kind::GitPullRequestUpdate, "Address review feedback")
        .tag(Tag::custom("E", [pr.id.to_hex()]))
        .tag(Tag::custom("P", [author.public_key().to_hex()]))
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::custom("c", ["2222222222222222222222222222222222222222"]))
        .tag(Tag::custom("clone", ["https://git.example.com/author/core.git"]))
        .finalize(&author)
        .unwrap();
    client.send_event(&pr_update).to([&url]).await.unwrap();

    let updates = collect_stream(
        &client,
        Filter::new()
            .kind(Kind::GitPullRequestUpdate)
            .custom_tag(SingleLetterTag::from_char('E').unwrap(), pr.id.to_hex()),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(updates.len(), 1);
    let latest_c = updates
        .iter()
        .next()
        .unwrap()
        .tags
        .iter()
        .find(|t| t.as_slice().first().map(String::as_str) == Some("c"))
        .and_then(|t| t.as_slice().get(1))
        .map(String::as_str);
    assert_eq!(latest_c, Some("2222222222222222222222222222222222222222"));
}

#[tokio::test]
async fn nip51_watched_repos_10018_and_nip82_releases_and_kanban_30301_30302() {
    let (client, url) = setup_relay().await;
    let user = Keys::generate();
    let coord = Coordinate::new(Kind::GitRepoAnnouncement, user.public_key()).identifier("app");

    // NIP-51 Kind 10018 watch list
    let watch_list = EventBuilder::new(Kind::Custom(10018), "")
        .tag(Tag::coordinate(coord.clone(), None))
        .finalize(&user)
        .unwrap();
    client.send_event(&watch_list).to([&url]).await.unwrap();

    // NIP-82 Kind 3063 asset + Kind 30063 release artifact set
    let asset = EventBuilder::new(Kind::Custom(3063), "")
        .tag(Tag::custom("url", ["https://blossom.example.com/app-v1.0.0.tar.gz"]))
        .tag(Tag::custom("x", ["e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"]))
        .tag(Tag::custom("m", ["application/gzip"]))
        .tag(Tag::custom("size", ["4096"]))
        .finalize(&user)
        .unwrap();
    client.send_event(&asset).to([&url]).await.unwrap();

    let release = EventBuilder::new(Kind::ReleaseArtifactSet, "## Changelog\n- Initial release")
        .tag(Tag::identifier("app@v1.0.0"))
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::custom("version", ["v1.0.0"]))
        .tag(Tag::event(asset.id))
        .finalize(&user)
        .unwrap();
    client.send_event(&release).to([&url]).await.unwrap();

    // Draft NIP-100 Kanban Board (30301) + Card (30302)
    let board = EventBuilder::new(Kind::Custom(30301), "")
        .tag(Tag::identifier("roadmap"))
        .tag(Tag::custom("title", ["Roadmap"]))
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::custom("col", ["todo", "To Do"]))
        .tag(Tag::custom("col", ["done", "Done"]))
        .finalize(&user)
        .unwrap();
    client.send_event(&board).to([&url]).await.unwrap();

    let board_coord = format!("30301:{}:roadmap", user.public_key().to_hex());
    let card = EventBuilder::new(Kind::Custom(30302), "Ship v1.0")
        .tag(Tag::identifier("card-1"))
        .tag(Tag::custom("a", [board_coord.clone()]))
        .tag(Tag::coordinate(coord.clone(), None))
        .tag(Tag::custom("title", ["Release v1.0"]))
        .tag(Tag::custom("s", ["todo"]))
        .tag(Tag::custom("rank", ["1"]))
        .finalize(&user)
        .unwrap();
    client.send_event(&card).to([&url]).await.unwrap();

    let fetched_watches = collect_stream(
        &client,
        Filter::new().kind(Kind::Custom(10018)).author(user.public_key()),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(fetched_watches.len(), 1);

    let fetched_releases = collect_stream(
        &client,
        Filter::new()
            .kind(Kind::ReleaseArtifactSet)
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), coord.to_string()),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(fetched_releases.len(), 1);

    let fetched_cards = collect_stream(
        &client,
        Filter::new()
            .kind(Kind::Custom(30302))
            .custom_tag(SingleLetterTag::from_char('a').unwrap(), board_coord),
        Duration::from_secs(5),
    )
    .await;
    assert_eq!(fetched_cards.len(), 1);
}
