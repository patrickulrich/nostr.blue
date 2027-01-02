pub enum NdbRequest {
    GetNoteDataById {
        id: [u8; 32],
        reply: tokio::sync::oneshot::Sender<Result<Option<NoteData>, String>>,
    },
    HasProfile {
        pubkey: [u8; 32],
        reply: tokio::sync::oneshot::Sender<Result<bool, String>>,
    },
    Subscribe {
        key: String,
        filter_jsons: Vec<String>,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    Unsubscribe {
        key: String,
    },
}

#[derive(Clone, Debug)]
pub struct NoteData {
    pub id: [u8; 32],
    pub pubkey: [u8; 32],
    pub kind: u16,
    pub content: String,
    pub created_at: u64,
    pub tags: Vec<Vec<String>>,
    pub sig: Vec<u8>,
}

#[derive(Clone, Debug)]
pub enum NdbEvent {
    SubscriptionUpdated {
        key: String,
        new_notes: Vec<NoteData>,
    },
}
