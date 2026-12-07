//! Messages as returned by REST and `MESSAGE_CREATE`/`MESSAGE_UPDATE`.
//! Every field is optional or defaulted: an unexpected shape drops a feature, never the message.

use serde::Deserialize;

use crate::guild::snowflake;

fn opt_snowflake<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.and_then(|s| s.parse().ok()))
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Author {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub bot: bool,
    /// Avatar hash; `None` means the default avatar.
    #[serde(default)]
    pub avatar: Option<String>,
}

impl Author {
    pub fn display_name(&self) -> &str {
        self.global_name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.username)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Attachment {
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub content_type: Option<String>,
    /// Media-proxy URL (resizable with `width`/`height` query parameters).
    #[serde(default)]
    pub proxy_url: String,
    /// Set for images and videos.
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

impl Attachment {
    pub fn is_image(&self) -> bool {
        self.width.is_some()
            && self.height.is_some()
            && self
                .content_type
                .as_deref()
                .is_some_and(|t| t.starts_with("image/"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct EmbedMedia {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Embed {
    /// "rich", "image", "gifv", "video", "article", "link", ...
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// RGB side-bar colour.
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default)]
    pub author: Option<EmbedText>,
    #[serde(default)]
    pub provider: Option<EmbedText>,
    #[serde(default)]
    pub footer: Option<EmbedText>,
    #[serde(default)]
    pub fields: Vec<EmbedField>,
    #[serde(default)]
    pub image: Option<EmbedMedia>,
    #[serde(default)]
    pub thumbnail: Option<EmbedMedia>,
}

/// `author` / `provider` carry `name`, `footer` carries `text`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct EmbedText {
    #[serde(default, alias = "text")]
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct EmbedField {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct Emoji {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub id: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
}

impl Emoji {
    /// The form the reaction endpoints take: the unicode emoji itself, or `name:id` for a custom one.
    pub fn api_key(&self) -> Option<String> {
        match (&self.name, self.id) {
            (Some(n), Some(id)) => Some(format!("{n}:{id}")),
            (Some(n), None) => Some(n.clone()),
            (None, _) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Reaction {
    #[serde(default)]
    pub emoji: Emoji,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub me: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Message {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(deserialize_with = "snowflake")]
    pub channel_id: u64,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub guild_id: Option<u64>,
    pub author: Author,
    #[serde(default)]
    pub content: String,
    /// ISO 8601, UTC.
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub edited_timestamp: Option<String>,
    /// 0 = default, 19 = reply; others are system messages.
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    #[serde(default)]
    pub embeds: Vec<Embed>,
    #[serde(default)]
    pub reactions: Vec<Reaction>,
    /// Users mentioned, with names: lets `<@id>` render as `@name`.
    #[serde(default)]
    pub mentions: Vec<Author>,
    #[serde(default)]
    pub referenced_message: Option<Box<Message>>,
    /// Echoed back from the client's send, used to dedupe the REST reply against the gateway event.
    #[serde(default)]
    pub nonce: Option<serde_json::Value>,
}

impl Message {
    pub fn nonce_str(&self) -> Option<String> {
        match self.nonce.as_ref()? {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_reply_with_everything() {
        let m: Message = serde_json::from_str(
            r#"{"id":"10","channel_id":"2","author":{"id":"3","username":"bob","global_name":"Bob"},
            "content":"hi","timestamp":"2026-12-04T15:37:01.000000+00:00","edited_timestamp":null,"type":19,
            "attachments":[{"id":"1","filename":"a.png","size":5,"url":"https://cdn/a.png","content_type":"image/png"}],
            "embeds":[{"title":"t","type":"rich"}],"reactions":[{"emoji":{"id":null,"name":"👍"},"count":2,"me":true}],
            "referenced_message":{"id":"9","channel_id":"2","author":{"id":"4","username":"al"},"content":"q"},
            "nonce":"123","unknown":{"x":1}}"#,
        )
        .unwrap();
        assert_eq!((m.id, m.author.display_name(), m.kind), (10, "Bob", 19));
        assert_eq!(m.referenced_message.as_ref().unwrap().content, "q");
        assert_eq!(m.reactions[0].emoji.name.as_deref(), Some("👍"));
        assert_eq!(m.nonce_str().as_deref(), Some("123"));
    }

    #[test]
    fn numeric_nonce_and_missing_fields() {
        let m: Message =
            serde_json::from_str(r#"{"id":"1","channel_id":"2","author":{"id":"3"},"nonce":99}"#)
                .unwrap();
        assert_eq!(m.nonce_str().as_deref(), Some("99"));
        assert_eq!((m.content.as_str(), m.author.display_name()), ("", ""));
    }
}
