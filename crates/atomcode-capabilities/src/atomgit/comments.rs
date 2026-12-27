//! Shared rules for the Issue and PR comment endpoints.

use super::models::Comment;
use serde_json::Value;

pub(super) enum CommentWrite<'a> {
    Create,
    Edit(u64),
    Reply(&'a str),
}

impl CommentWrite<'_> {
    /// A nonempty response needs affirmative evidence. Deserializing Comment
    /// alone is insufficient: every field has a default, even for error objects.
    /// Return only static diagnostics, never a server-supplied field value.
    pub(super) fn decode(self, bytes: &[u8]) -> Result<Comment, &'static str> {
        let invalid = "invalid comment response";
        let mut comment = if bytes.iter().all(u8::is_ascii_whitespace) {
            Comment::default()
        } else {
            let mut value: Value = serde_json::from_slice(bytes).map_err(|_| invalid)?;
            let acknowledged = super::client::check_write_status(&value)?;
            let data = value.as_object_mut().ok_or(invalid)?;
            // The discussion reply endpoint uses id for the *discussion*
            // and noteId for the new comment. Older responses have just a
            // numeric comment id. Never present the discussion as a note.
            if let Self::Reply(discussion) = self {
                if let Some(note) = data.remove("noteId") {
                    data.insert("id".into(), note);
                } else if data.get("id").is_some_and(|id| {
                    id == discussion || id.as_u64().is_some_and(|n| n.to_string() == discussion)
                }) {
                    data.remove("id");
                }
            }
            let has_id = data.contains_key("id");
            let comment: Comment = serde_json::from_value(value).map_err(|_| invalid)?;
            if comment.id == 0 && (has_id || !acknowledged) {
                return Err("missing or invalid comment confirmation");
            }
            comment
        };

        if let Self::Edit(target) = self {
            if comment.id != 0 && comment.id != target {
                return Err("response comment ID differs from the edited comment");
            }
            comment.id = target;
        }
        comment.id_known = comment.id != 0;
        Ok(comment)
    }
}

#[derive(Default)]
pub(crate) struct CommentQuery {
    pub sort: Option<String>,
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub direction: Option<String>,
    pub latest: bool,
}

impl CommentQuery {
    /// Preserve the server's defaults for old calls. The two endpoints
    /// use different parameter names for creation order.
    pub(super) fn params(
        &self,
        order_key: &'static str,
    ) -> Result<Vec<(&'static str, String)>, String> {
        if self.sort.as_deref().is_some_and(|sort| sort != "created") {
            return Err(
                "comment_view supports creation order only. Use direction=asc or desc.".into(),
            );
        }
        if self.page == Some(0) || matches!(self.per_page, Some(0 | 101..)) {
            return Err("comment_view requires page >= 1 and per_page in 1..=100".into());
        }
        let mut direction = self.direction.as_deref();
        let mut per_page = self.per_page;
        if !matches!(direction, None | Some("asc" | "desc")) {
            return Err("comment_view direction must be asc or desc".into());
        }
        if self.latest {
            if self.page.is_some_and(|p| p != 1) || direction == Some("asc") {
                return Err("latest requires page 1 and descending order".into());
            }
            direction = Some("desc");
            per_page.get_or_insert(1);
        }
        let mut query = Vec::new();
        if let Some(page) = self.page {
            query.push(("page", page.to_string()));
        }
        if let Some(size) = per_page {
            query.push(("per_page", size.to_string()));
        }
        if let Some(order) = direction {
            query.push((order_key, order.to_string()));
        }
        Ok(query)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_content_and_explicit_success_do_not_invent_an_id() {
        for body in [
            "",
            " \r\n",
            r#"{"ok":true}"#,
            r#"{"success":true,"id_known":true}"#,
        ] {
            let created = CommentWrite::Create.decode(body.as_bytes()).unwrap();
            assert!(!created.id_known);
            let edited = CommentWrite::Edit(77).decode(body.as_bytes()).unwrap();
            assert!(edited.id_known);
            assert_eq!(edited.id, 77);
        }
        let created = CommentWrite::Create
            .decode(br#"{"id":"88","id_known":false}"#)
            .unwrap();
        assert!(created.id_known);
        assert_eq!(created.id, 88);
    }

    #[test]
    fn ambiguous_or_failed_responses_never_confirm_a_write() {
        for body in [
            "not json",
            "null",
            "[]",
            "{}",
            r#"{"message":"error"}"#,
            r#"{"id":0}"#,
            r#"{"id":"0","ok":true}"#,
            r#"{"id":null}"#,
            r#"{"ok":false,"error":"not saved"}"#,
            r#"{"success":false,"id":77}"#,
            r#"{"error":"refused","id":77}"#,
            r#"{"ok":true,"errors":["denied"]}"#,
            r#"{"ok":"yes","id":77}"#,
        ] {
            for kind in [
                CommentWrite::Create,
                CommentWrite::Edit(77),
                CommentWrite::Reply("abc"),
            ] {
                assert!(kind.decode(body.as_bytes()).is_err(), "{body}");
            }
        }
        assert!(CommentWrite::Edit(77).decode(br#"{"id":"78"}"#).is_err());
    }

    #[test]
    fn a_reply_uses_the_note_id_and_never_the_discussion_id() {
        for body in [
            r#"{"id":"abc","noteId":72}"#,
            r#"{"id":"abc","noteId":"72"}"#,
            r#"{"id":72}"#,
        ] {
            let reply = CommentWrite::Reply("abc").decode(body.as_bytes()).unwrap();
            assert!(reply.id_known);
            assert_eq!(reply.id, 72);
        }
        assert!(CommentWrite::Reply("77").decode(br#"{"id":"77"}"#).is_err());
        assert!(CommentWrite::Reply("abc")
            .decode(br#"{"id":"abc","noteId":0}"#)
            .is_err());
    }

    #[test]
    fn default_query_keeps_platform_defaults() {
        assert!(CommentQuery::default().params("order").unwrap().is_empty());
    }
}
