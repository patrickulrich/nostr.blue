//! Opt-in writes to a single BTCMap v4 origin. Never accept a path or a
//! destination from an API response for an authenticated request.
use super::Client;
use nostrblue_platform::http;
use nostrblue_protocol::places::PlaceRecord;
use reqwest::Method;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

#[derive(Deserialize, Serialize)]
pub struct Account {
    server: String,
    token: String,
    pub npub: String,
    pub username: String,
}
#[derive(Deserialize)]
struct Login {
    token: String,
    npub: String,
    username: String,
}
#[derive(Deserialize)]
pub struct Saved {
    pub id: u64,
    pub name: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}
#[derive(Deserialize)]
struct Invoice {
    invoice: String,
}
#[derive(Deserialize)]
pub struct Quotes {
    pub quote_30d_sat: u64,
    pub quote_90d_sat: u64,
    pub quote_365d_sat: u64,
}
#[derive(Deserialize)]
pub struct CommentQuote {
    pub quote_sat: u64,
}

async fn response<T: DeserializeOwned>(req: reqwest::RequestBuilder) -> Result<T, String> {
    let r = http::send_with_timeout(req, "BTCMap")
        .await
        .map_err(|_| "BTCMap did not respond. Check the result before trying again.")?;
    if r.status().as_u16() == 401 {
        return Err("BTCMap session expired. Disconnect and reconnect.".into());
    }
    if !r.status().is_success() {
        return Err(format!(
            "BTCMap rejected this request ({})",
            r.status().as_u16()
        ));
    }
    http::read_response_json_bounded(r, 4 << 20)
        .await
        .map_err(|_| "Invalid BTCMap response".into())
}
impl Client {
    pub fn login_url(&self) -> String {
        format!("{}/auth/nostr", self.base())
    }
    pub async fn connect(
        &self,
        signed_url: &str,
        header: &str,
        profile: Option<&Value>,
    ) -> Result<Account, String> {
        let url = http::validate_outbound_url(&self.login_url(), false)?;
        if url.scheme() != "https" || url.as_str() != signed_url {
            return Err("BTCMap sign-in URL changed".into());
        }
        let mut req = http::http_client()?
            .post(url)
            .header("Authorization", header);
        if let Some(profile) = profile {
            req = req.json(&json!({"profile": profile}));
        }
        let login: Login = response(req).await?;
        if login.token.is_empty() {
            return Err("Missing BTCMap token".into());
        }
        Ok(Account {
            server: self.base().into(),
            token: login.token,
            npub: login.npub,
            username: login.username,
        })
    }
}
impl Account {
    pub fn for_server(&self, c: &Client) -> bool {
        self.server == c.base() && self.server.starts_with("https://")
    }
    fn request(&self, m: Method, path: &str) -> Result<reqwest::RequestBuilder, String> {
        let url = http::validate_outbound_url(&format!("{}/{path}", self.server), false)?;
        if url.scheme() != "https" {
            return Err("BTCMap requires HTTPS".into());
        }
        Ok(http::http_client()?
            .request(m, url)
            .bearer_auth(&self.token))
    }
    async fn post(&self, path: &str, body: Value) -> Result<(), String> {
        response::<Value>(self.request(Method::POST, path)?.json(&body))
            .await
            .map(|_| ())
    }
    pub async fn disconnect(&self) -> Result<(), String> {
        self.post("auth/signout", json!({})).await
    }
    pub async fn saved(&self) -> Result<Vec<Saved>, String> {
        response(self.request(Method::GET, "places/saved")?).await
    }
    pub async fn save(&self, id: u64, save: bool) -> Result<(), String> {
        if save {
            self.post("places/saved", json!(id)).await
        } else {
            response::<Value>(self.request(Method::DELETE, &format!("places/saved/{id}"))?)
                .await
                .map(|_| ())
        }
    }
    pub async fn photo(&self, id: u64, photo: &str) -> Result<(), String> {
        self.post(&format!("places/{id}/images"), json!({"data_base64":photo}))
            .await
    }
    pub async fn report(
        &self,
        id: u64,
        verify: bool,
        comment: &str,
        photos: &[String],
    ) -> Result<(), String> {
        if photos.len() > 5 {
            return Err("Choose up to five evidence photos".into());
        }
        let kind = if verify { "verification" } else { "issue" };
        let photos = photos
            .iter()
            .map(|s| json!({"data_base64":s}))
            .collect::<Vec<_>>();
        self.post(
            "place-reports",
            json!({"place_id":id,"type":kind,"extra_fields":{"comment":comment},"photos":photos}),
        )
        .await
    }
    pub async fn submit(&self, p: &PlaceRecord) -> Result<(), String> {
        let category = p
            .fields
            .get("amenity")
            .filter(|s| !s.trim().is_empty())
            .ok_or("Enter a category first")?;
        self.post("place-submissions",json!({"lat":p.point.lat,"lon":p.point.lon,"category":category,"name":p.name,"extra_fields":p.fields})).await
    }
    pub async fn boosts(&self) -> Result<Quotes, String> {
        response(self.request(Method::GET, "place-boosts/quote")?).await
    }
    pub async fn comment_quote(&self) -> Result<CommentQuote, String> {
        response(self.request(Method::GET, "place-comments/quote")?).await
    }
    pub async fn order(&self, id: u64, days: Option<u16>, text: &str) -> Result<String, String> {
        let id = id.to_string();
        let (path, data) = match days {
            Some(n @ (30 | 90 | 365)) => ("place-boosts", json!({"place_id":id,"days":n})),
            None if !text.trim().is_empty() => (
                "place-comments",
                json!({"place_id":id,"comment":text.trim(),"anonymous":true}),
            ),
            _ => return Err("Choose a boost duration or enter a comment".into()),
        };
        Ok(
            response::<Invoice>(self.request(Method::POST, path)?.json(&data))
                .await?
                .invoice,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn token_belongs_to_one_server() {
        let public = Client::new("").unwrap();
        let account = Account {
            server: public.base().into(),
            token: String::new(),
            npub: String::new(),
            username: String::new(),
        };
        assert!(account.for_server(&public));
        assert!(!account.for_server(&Client::new("https://example.org").unwrap()));
        assert_eq!(public.login_url(), "https://api.btcmap.org/v4/auth/nostr");
    }
}
