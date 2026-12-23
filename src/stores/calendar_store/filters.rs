use super::*;
use crate::utils::calendar_time;

/// Time filter for `/events` discovery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimeFilter {
    #[default]
    All,
    Today,
    Tomorrow,
    ThisWeekend,
    ThisWeek,
    ThisMonth,
    Upcoming,
    Past,
}

impl TimeFilter {
    pub fn label(&self) -> &'static str {
        match self {
            TimeFilter::All => "All",
            TimeFilter::Today => "Today",
            TimeFilter::Tomorrow => "Tomorrow",
            TimeFilter::ThisWeekend => "This Weekend",
            TimeFilter::ThisWeek => "This Week",
            TimeFilter::ThisMonth => "This Month",
            TimeFilter::Upcoming => "Upcoming",
            TimeFilter::Past => "Past",
        }
    }

    pub fn as_query(&self) -> &'static str {
        match self {
            TimeFilter::All => "all",
            TimeFilter::Today => "today",
            TimeFilter::Tomorrow => "tomorrow",
            TimeFilter::ThisWeekend => "weekend",
            TimeFilter::ThisWeek => "week",
            TimeFilter::ThisMonth => "month",
            TimeFilter::Upcoming => "upcoming",
            TimeFilter::Past => "past",
        }
    }

    pub fn from_query(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "today" => Some(Self::Today),
            "tomorrow" => Some(Self::Tomorrow),
            "weekend" | "this_weekend" => Some(Self::ThisWeekend),
            "week" | "this_week" => Some(Self::ThisWeek),
            "month" | "this_month" => Some(Self::ThisMonth),
            "upcoming" => Some(Self::Upcoming),
            "past" => Some(Self::Past),
            _ => None,
        }
    }
}

/// Location format filter for events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocationFilter {
    #[default]
    All,
    InPerson,
    Online,
}

impl LocationFilter {
    pub fn label(&self) -> &'static str {
        match self {
            LocationFilter::All => "All",
            LocationFilter::InPerson => "In-Person",
            LocationFilter::Online => "Online",
        }
    }

    pub fn as_query(&self) -> &'static str {
        match self {
            LocationFilter::All => "all",
            LocationFilter::InPerson => "inperson",
            LocationFilter::Online => "online",
        }
    }

    pub fn from_query(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "inperson" | "in-person" | "physical" => Some(Self::InPerson),
            "online" | "virtual" => Some(Self::Online),
            _ => None,
        }
    }
}

/// Event type filter (Calendar vs Meetings).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventTypeFilter {
    #[default]
    All,
    Calendar,
    Meetings,
}

impl EventTypeFilter {
    pub fn label(&self) -> &'static str {
        match self {
            EventTypeFilter::All => "All Events",
            EventTypeFilter::Calendar => "Calendar Events",
            EventTypeFilter::Meetings => "Meetings",
        }
    }
}

/// Sort order for `/events` discovery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EventSortOrder {
    #[default]
    Soonest,
    Popular,
    FriendsGoing,
    Newest,
}

impl EventSortOrder {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Soonest => "Soonest",
            Self::Popular => "Most RSVPs",
            Self::FriendsGoing => "Friends Going",
            Self::Newest => "Recently Added",
        }
    }

    pub fn as_query(&self) -> &'static str {
        match self {
            Self::Soonest => "soonest",
            Self::Popular => "popular",
            Self::FriendsGoing => "friends",
            Self::Newest => "newest",
        }
    }

    pub fn from_query(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "soonest" => Some(Self::Soonest),
            "popular" => Some(Self::Popular),
            "friends" | "friends_going" => Some(Self::FriendsGoing),
            "newest" => Some(Self::Newest),
            _ => None,
        }
    }
}

/// Filter state for events.
#[derive(Clone, Debug, PartialEq)]
pub struct EventFilterState {
    pub search_term: String,
    pub time_filter: TimeFilter,
    pub location_filter: LocationFilter,
    pub event_type_filter: EventTypeFilter,
    pub hashtag: Option<String>,
    /// Optional custom inclusive start date (`YYYY-MM-DD`).
    pub custom_start_date: Option<String>,
    /// Optional custom inclusive end date (`YYYY-MM-DD`).
    pub custom_end_date: Option<String>,
    /// Hide events that have ended (default: true).
    pub hide_ended: bool,
    /// Hide cancelled events from discovery (default: true).
    pub hide_cancelled: bool,
}

impl Default for EventFilterState {
    fn default() -> Self {
        Self {
            search_term: String::new(),
            time_filter: TimeFilter::default(),
            location_filter: LocationFilter::default(),
            event_type_filter: EventTypeFilter::default(),
            hashtag: None,
            custom_start_date: None,
            custom_end_date: None,
            hide_ended: true,
            hide_cancelled: true,
        }
    }
}

impl EventFilterState {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Multi-field case-insensitive text matching for client-side event filtering.
pub fn event_matches_search_term(event: &UnifiedEvent, term_lower: &str) -> bool {
    if term_lower.is_empty() {
        return true;
    }
    let words: Vec<&str> = term_lower.split_whitespace().collect();
    if words.is_empty() {
        return true;
    }
    let host_name = crate::stores::profiles::get_cached_profile(event.pubkey())
        .and_then(|p| p.display_name.or(p.name))
        .unwrap_or_default()
        .to_lowercase();
    let haystack = format!(
        "{} {} {} {} {} {} {}",
        event.title().to_lowercase(),
        event.summary().unwrap_or("").to_lowercase(),
        event.content().to_lowercase(),
        event.locations().join(" ").to_lowercase(),
        event.venue_name().unwrap_or("").to_lowercase(),
        event.hashtags().join(" ").to_lowercase(),
        host_name,
    );
    words.iter().all(|w| haystack.contains(w))
}

/// Filter unified events using viewer-local time bounds.
pub fn filter_events(events: &[UnifiedEvent], filters: &EventFilterState) -> Vec<UnifiedEvent> {
    filter_events_with_nip50(events, filters, false)
}

/// Filter unified events with option to skip client-side text search when
/// results came from NIP-50 relay search.
pub fn filter_events_with_nip50(
    events: &[UnifiedEvent],
    filters: &EventFilterState,
    from_nip50: bool,
) -> Vec<UnifiedEvent> {
    let now_secs = crate::platform::timestamp::now_secs();
    let (today_start, today_end) = calendar_time::local_day_bounds(now_secs);
    let (tomorrow_start, tomorrow_end) = calendar_time::local_tomorrow_bounds(now_secs);
    let (weekend_start, weekend_end) = calendar_time::this_weekend_bounds(now_secs);
    let (week_start, week_end) = calendar_time::local_this_week_bounds(now_secs);
    let (month_start, month_end) = calendar_time::local_this_month_bounds(now_secs);

    let custom_start_ts = filters
        .custom_start_date
        .as_deref()
        .and_then(|s| chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
        .and_then(calendar_time::local_midnight_ts);
    let custom_end_ts = filters
        .custom_end_date
        .as_deref()
        .and_then(|s| chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
        .and_then(|d| d.succ_opt())
        .and_then(calendar_time::local_midnight_ts);

    let term_lower = filters.search_term.trim().to_lowercase();

    events
        .iter()
        .filter(|event| {
            if filters.hide_cancelled && event.is_cancelled() {
                return false;
            }
            if filters.hide_ended && filters.time_filter != TimeFilter::Past {
                let end_ts = event.effective_end_timestamp();
                let grace_period = 3_600;
                if end_ts < now_secs.saturating_sub(grace_period) {
                    return false;
                }
            }
            if !from_nip50 && !term_lower.is_empty() && !event_matches_search_term(event, &term_lower)
            {
                return false;
            }
            match filters.event_type_filter {
                EventTypeFilter::All => {}
                EventTypeFilter::Calendar => {
                    if !event.is_calendar_event() {
                        return false;
                    }
                }
                EventTypeFilter::Meetings => {
                    if event.is_calendar_event() {
                        return false;
                    }
                }
            }
            let start_ts = event.start_timestamp();
            let end_ts = event.effective_end_timestamp();
            if let Some(cs) = custom_start_ts
                && end_ts < cs
            {
                return false;
            }
            if let Some(ce) = custom_end_ts
                && start_ts >= ce
            {
                return false;
            }
            match filters.time_filter {
                TimeFilter::All => {}
                TimeFilter::Today => {
                    if start_ts >= today_end || end_ts < today_start {
                        return false;
                    }
                }
                TimeFilter::Tomorrow => {
                    if start_ts >= tomorrow_end || end_ts < tomorrow_start {
                        return false;
                    }
                }
                TimeFilter::ThisWeekend => {
                    if start_ts >= weekend_end || end_ts < weekend_start {
                        return false;
                    }
                }
                TimeFilter::ThisWeek => {
                    if start_ts >= week_end || end_ts < week_start {
                        return false;
                    }
                }
                TimeFilter::ThisMonth => {
                    if start_ts >= month_end || end_ts < month_start {
                        return false;
                    }
                }
                TimeFilter::Upcoming => {
                    if end_ts < now_secs {
                        return false;
                    }
                }
                TimeFilter::Past => {
                    if end_ts >= now_secs {
                        return false;
                    }
                }
            }
            match filters.location_filter {
                LocationFilter::All => {}
                LocationFilter::InPerson => {
                    if !event.is_in_person() {
                        return false;
                    }
                }
                LocationFilter::Online => {
                    if !event.is_online() {
                        return false;
                    }
                }
            }
            if let Some(tag) = &filters.hashtag {
                let tag_lc = tag.to_lowercase();
                if !event.hashtags().iter().any(|t| t.to_lowercase() == tag_lc) {
                    return false;
                }
            }
            true
        })
        .cloned()
        .collect()
}

/// Sort events soonest-first (fixing the legacy image-before-everything bug),
/// with live rooms happening now prioritized at the very top.
pub fn sort_events_for_display(events: &mut [UnifiedEvent]) {
    sort_events_by(events, EventSortOrder::Soonest, None);
}

/// Sort events by a chosen [`EventSortOrder`].
pub fn sort_events_by(
    events: &mut [UnifiedEvent],
    order: EventSortOrder,
    follows_going_counts: Option<&HashMap<String, usize>>,
) {
    match order {
        EventSortOrder::Soonest => {
            events.sort_by(|a, b| {
                b.is_live()
                    .cmp(&a.is_live())
                    .then_with(|| a.start_timestamp().cmp(&b.start_timestamp()))
                    .then_with(|| a.coordinate().cmp(b.coordinate()))
            });
        }
        EventSortOrder::Popular => {
            events.sort_by(|a, b| {
                let a_cnt = super::get_rsvp_count(a.coordinate());
                let b_cnt = super::get_rsvp_count(b.coordinate());
                b_cnt
                    .cmp(&a_cnt)
                    .then_with(|| a.start_timestamp().cmp(&b.start_timestamp()))
                    .then_with(|| a.coordinate().cmp(b.coordinate()))
            });
        }
        EventSortOrder::FriendsGoing => {
            events.sort_by(|a, b| {
                let a_cnt = follows_going_counts
                    .and_then(|m| m.get(a.coordinate()).copied())
                    .unwrap_or(0);
                let b_cnt = follows_going_counts
                    .and_then(|m| m.get(b.coordinate()).copied())
                    .unwrap_or(0);
                b_cnt
                    .cmp(&a_cnt)
                    .then_with(|| a.start_timestamp().cmp(&b.start_timestamp()))
                    .then_with(|| a.coordinate().cmp(b.coordinate()))
            });
        }
        EventSortOrder::Newest => {
            events.sort_by(|a, b| {
                b.created_at()
                    .cmp(&a.created_at())
                    .then_with(|| a.coordinate().cmp(b.coordinate()))
            });
        }
    }
}

/// Combined filter for all discoverable event kinds (NIP-52 + NIP-53 meetings)
/// in a single REQ.
pub fn all_events_filter(limit: usize, until: Option<u64>) -> Filter {
    let mut filter = Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
            Kind::Custom(KIND_MEETING_SPACE),
            Kind::Custom(KIND_MEETING_ROOM),
        ])
        .limit(limit);
    if let Some(ts) = until {
        filter = filter.until(Timestamp::from(ts));
    }
    filter
}

/// Build filter for calendar events (date and time-based).
pub fn calendar_events_filter(limit: usize) -> Filter {
    Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        ])
        .limit(limit)
}

/// Build filter for calendar events since a timestamp.
pub fn calendar_events_filter_since(since: u64, limit: usize) -> Filter {
    Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        ])
        .since(Timestamp::from(since))
        .limit(limit)
}

/// Build filter for meetings (spaces and rooms).
pub fn meetings_filter(limit: usize) -> Filter {
    Filter::new()
        .kinds([
            Kind::Custom(KIND_MEETING_SPACE),
            Kind::Custom(KIND_MEETING_ROOM),
        ])
        .limit(limit)
}

/// Build filter for calendar events until a timestamp (for pagination).
pub fn calendar_events_filter_until(until: u64, limit: usize) -> Filter {
    Filter::new()
        .kinds([
            Kind::Custom(KIND_DATE_CALENDAR_EVENT),
            Kind::Custom(KIND_TIME_CALENDAR_EVENT),
        ])
        .until(Timestamp::from(until))
        .limit(limit)
}

/// Build filter for meetings until a timestamp (for pagination).
pub fn meetings_filter_until(until: u64, limit: usize) -> Filter {
    Filter::new()
        .kinds([
            Kind::Custom(KIND_MEETING_SPACE),
            Kind::Custom(KIND_MEETING_ROOM),
        ])
        .until(Timestamp::from(until))
        .limit(limit)
}

/// Build filter for RSVPs to a specific event.
pub fn rsvps_filter(event_coordinate: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_CALENDAR_RSVP))
        .custom_tag(SingleLetterTag::from_char('a').unwrap(), event_coordinate)
}

/// Build filter for user's RSVPs.
pub fn my_rsvps_filter(pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_CALENDAR_RSVP))
        .author(pubkey)
}

/// Build filter for availability templates by author.
pub fn availability_templates_filter(pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_AVAILABILITY_TEMPLATE))
        .author(pubkey)
}

/// Build filter for availability blocks by author.
pub fn availability_blocks_filter(pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_AVAILABILITY_BLOCK))
        .author(pubkey)
}

/// Build filter for specific event by coordinate.
pub fn event_by_coordinate_filter(pubkey: PublicKey, kind: u16, identifier: &str) -> Filter {
    Filter::new()
        .kind(Kind::Custom(kind))
        .author(pubkey)
        .identifier(identifier)
}

/// Build filter for calendars by author.
pub fn calendars_filter(pubkey: PublicKey) -> Filter {
    Filter::new()
        .kind(Kind::Custom(KIND_CALENDAR))
        .author(pubkey)
}
