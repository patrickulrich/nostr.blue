use super::worker::send_request;
use super::commands::NdbRequest;

pub enum SubKey {
    FollowingFeed,
}

impl SubKey {
    pub fn as_str(&self) -> String {
        match self {
            Self::FollowingFeed => "following-feed".into(),
        }
    }
}

pub async fn subscribe(key: SubKey, filter_jsons: Vec<String>) -> Result<(), String> {
    let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
    send_request(NdbRequest::Subscribe {
        key: key.as_str(),
        filter_jsons,
        reply: reply_tx,
    })?;
    reply_rx.await.map_err(|e| e.to_string())?
}

pub async fn unsubscribe(key: SubKey) -> Result<(), String> {
    send_request(NdbRequest::Unsubscribe {
        key: key.as_str(),
    })?;
    Ok(())
}
