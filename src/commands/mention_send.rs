use std::{borrow::Cow, convert::TryFrom};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use matrix_sdk::ruma::OwnedUserId;
use weechat::{
    buffer::Buffer,
    hooks::{CommandRun, CommandRunCallback},
    Prefix, ReturnCode, Weechat,
};

use crate::{room::MatrixMention, Servers, PLUGIN_NAME};

pub struct MentionSendCommand {
    servers: Servers,
}

impl MentionSendCommand {
    pub fn create(servers: &Servers) -> Result<CommandRun, ()> {
        CommandRun::new(
            "/matrix-send *",
            MentionSendCommand {
                servers: servers.clone(),
            },
        )
    }

    fn parse_user_id(value: &str) -> Result<OwnedUserId, String> {
        OwnedUserId::try_from(value)
            .map_err(|_| format!("invalid Matrix user ID: {}", value))
    }

    fn parse_payload(
        encoded: &str,
    ) -> Result<(String, Vec<MatrixMention>), String> {
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| "invalid encoded mention payload".to_owned())?;
        let payload: serde_json::Value = serde_json::from_slice(&bytes)
            .map_err(|_| "invalid mention payload".to_owned())?;
        let body = payload
            .get("body")
            .and_then(|value| value.as_str())
            .filter(|body| !body.is_empty())
            .ok_or_else(|| "mention message body is empty".to_owned())?
            .to_owned();
        let mut mentions = payload
            .get("mentions")
            .and_then(|value| value.as_array())
            .map(|mentions| {
                mentions
                    .iter()
                    .map(|value| {
                        let mention = value.as_object().ok_or_else(|| {
                            "mention entry is not an object".to_owned()
                        })?;
                        let label = mention
                            .get("label")
                            .and_then(|value| value.as_str())
                            .filter(|label| !label.is_empty())
                            .ok_or_else(|| "mention label is empty".to_owned())?
                            .to_owned();
                        let user_id = mention
                            .get("user_id")
                            .and_then(|value| value.as_str())
                            .ok_or_else(|| {
                                "mention user ID is not a string".to_owned()
                            })
                            .and_then(Self::parse_user_id)?;

                        Ok(MatrixMention { label, user_id })
                    })
                    .collect::<Result<Vec<_>, String>>()
            })
            .transpose()?
            .unwrap_or_default();

        if mentions.is_empty() {
            mentions = payload
                .get("user_ids")
                .and_then(|value| value.as_array())
                .ok_or_else(|| "mention payload has no user IDs".to_owned())?
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .ok_or_else(|| {
                            "mention user ID is not a string".to_owned()
                        })
                        .and_then(Self::parse_user_id)
                        .map(|user_id| MatrixMention {
                            label: String::new(),
                            user_id,
                        })
                })
                .collect::<Result<Vec<_>, _>>()?;
        }

        let user_ids = payload
            .get("user_ids")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| "mention user ID is not a string".to_owned())
                    .and_then(Self::parse_user_id)
            })
            .collect::<Result<Vec<_>, _>>()?;
        for user_id in user_ids {
            if !mentions.iter().any(|mention| mention.user_id == user_id) {
                mentions.push(MatrixMention {
                    label: String::new(),
                    user_id,
                });
            }
        }

        if mentions.is_empty() {
            return Err("mention payload has no user IDs".to_owned());
        }

        Ok((body, mentions))
    }

    fn print_error(buffer: &Buffer, message: &str) {
        buffer.print(&format!(
            "{}{}: {}",
            Weechat::prefix(Prefix::Error),
            PLUGIN_NAME,
            message
        ));
    }
}

impl CommandRunCallback for MentionSendCommand {
    fn callback(
        &mut self,
        _: &Weechat,
        buffer: &Buffer,
        command: Cow<str>,
    ) -> ReturnCode {
        let Some(room) = self.servers.find_room(buffer) else {
            return ReturnCode::Ok;
        };
        let Some(encoded) = command
            .strip_prefix("/matrix-send ")
            .map(str::trim)
            .filter(|value| !value.is_empty())
        else {
            Self::print_error(buffer, "missing mention payload");
            return ReturnCode::OkEat;
        };
        let (body, mentions) = match Self::parse_payload(encoded) {
            Ok(payload) => payload,
            Err(error) => {
                Self::print_error(buffer, &error);
                return ReturnCode::OkEat;
            }
        };
        let content = room.mention_message_content(buffer, body, mentions);

        Weechat::spawn(async move { room.send_message(content).await })
            .detach();

        ReturnCode::OkEat
    }
}

#[cfg(test)]
mod tests {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use matrix_sdk::ruma::owned_user_id;

    use super::MentionSendCommand;

    #[test]
    fn mention_payload_keeps_body_and_matrix_ids() {
        let encoded = URL_SAFE_NO_PAD.encode(
            br#"{"body":"hello @Ada","user_ids":["@ada:example.org"]}"#,
        );
        let (body, mentions) =
            MentionSendCommand::parse_payload(&encoded).unwrap();

        assert_eq!(body, "hello @Ada");
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].label, "");
        assert_eq!(mentions[0].user_id, owned_user_id!("@ada:example.org"));
    }

    #[test]
    fn mention_payload_keeps_labels_for_html_links() {
        let encoded = URL_SAFE_NO_PAD.encode(
            br#"{"body":"hello @Ada","mentions":[{"label":"@Ada","user_id":"@ada:example.org"}],"user_ids":["@ada:example.org"]}"#,
        );
        let (body, mentions) =
            MentionSendCommand::parse_payload(&encoded).unwrap();

        assert_eq!(body, "hello @Ada");
        assert_eq!(mentions.len(), 1);
        assert_eq!(mentions[0].label, "@Ada");
        assert_eq!(mentions[0].user_id, owned_user_id!("@ada:example.org"));
    }

    #[test]
    fn mention_payload_rejects_non_matrix_ids() {
        let encoded =
            URL_SAFE_NO_PAD.encode(br#"{"body":"hello","user_ids":["Ada"]}"#);

        assert!(MentionSendCommand::parse_payload(&encoded).is_err());
    }
}
