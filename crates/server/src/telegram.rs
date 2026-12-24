//! Telegram chats of the change notifications: what changes.rs writes, sent by
//! a bot of the admin's (Bot API, core.telegram.org/bots/api). The token of
//! the bot is a secret, and it is a part of every address of the API: no error
//! text leaves this module with it.

use crate::config::TelegramChat;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::time::Duration;

/// The only address the tokens go to.
const API: &str = "https://api.telegram.org";
/// The longest message, in characters without the markup.
const MAX_TEXT: usize = 4096;
/// The longest wait Telegram may ask for (seconds); a message told to wait
/// longer is given up.
const MAX_WAIT: u64 = 300;
/// Chats at most (as changes::MAX_WEBHOOKS).
pub const MAX_CHATS: usize = 4;

/// The token of a bot as @BotFather gives it: a number, a colon and a key of
/// letters, digits, `-` and `_`. Nothing else becomes a part of an address.
pub fn token_ok(token: &str) -> bool {
    let Some((id, key)) = token.split_once(':') else { return false };
    (5..=16).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_digit())
        && (30..=64).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// A chat: its number (negative for a group or a channel), or `@name` of a
/// public group or channel.
pub fn chat_ok(chat: &str) -> bool {
    if let Some(name) = chat.strip_prefix('@') {
        return (4..=32).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_alphabetic())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    }
    let digits = chat.strip_prefix('-').unwrap_or(chat);
    (1..=16).contains(&digits.len()) && !digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit())
}

/// The chats as the interface sends them: it never has their tokens, so one it
/// keeps comes with its `id` (its place in the list it was sent) and an empty
/// `token` (as changes::webhooks_from). True with the list: a token or a chat
/// that is none (left out, or the saved one kept).
pub fn chats_from(list: &[Value], saved: &[TelegramChat]) -> (Vec<TelegramChat>, bool) {
    let mut out: Vec<TelegramChat> = Vec::new();
    let mut invalid = false;
    for c in list.iter().take(MAX_CHATS) {
        let kept = c["id"].as_u64().and_then(|i| saved.get(i as usize));
        let text = |key: &str| c[key].as_str().map(str::trim).unwrap_or("");
        let (token, chat) = (text("token"), text("chat"));
        if kept.is_none() && token.is_empty() && chat.is_empty() {
            continue;
        }
        let chosen = |new: &str, ok: bool, old: Option<&String>| if ok { Some(new.to_string()) } else { old.cloned() };
        invalid |= !chat_ok(chat) || !(token_ok(token) || token.is_empty() && kept.is_some());
        let token = chosen(token, token_ok(token), kept.map(|k| &k.token));
        let chat = chosen(chat, chat_ok(chat), kept.map(|k| &k.chat));
        let (Some(token), Some(chat)) = (token, chat) else { continue };
        // (one chat twice: its messages once)
        if out.iter().any(|x| x.token == token && x.chat.eq_ignore_ascii_case(&chat)) {
            continue;
        }
        let lang = c["lang"].as_str().filter(|l| crate::changes::LANGS.contains(l)).map(String::from);
        out.push(TelegramChat { token, chat, lang });
    }
    (out, invalid)
}

/// The markup characters of a text (HTML) as entities.
pub fn entities(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Text from the air in a message, shown as it is and in its line. Telegram
/// makes links by itself too, of `@name`, `#word`, `/word`, `$WORD`,
/// `name.example` and 192.0.2.1: a word joiner, which shows nothing, after
/// the sign prevents it.
pub fn escape(s: &str) -> String {
    let s = entities(s);
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(if c.is_control() { ' ' } else { c });
        if matches!(c, '@' | '#' | '/' | '$' | '.') && chars.peek().is_some_and(|n| n.is_alphanumeric() || *n == '_') {
            out.push('\u{2060}');
        }
    }
    out
}

/// A message of at most `max` characters as shown (an entity is one, a tag
/// none; counted in UTF-16 units, never fewer than Telegram counts): a longer
/// one ends with an ellipsis, not inside of a tag or an entity, and its bold
/// text is closed.
fn cut(html: &str, max: usize) -> String {
    let (mut shown, mut bold, mut at) = (0, false, 0);
    // where to cut when the whole does not fit, and whether bold there
    let mut end = None;
    while let Some(c) = html[at..].chars().next() {
        let rest = &html[at..];
        let to = |sign: char| rest.find(sign).map_or(rest.len(), |i| i + 1);
        let (len, width) = match c {
            '<' => (to('>'), 0),
            '&' => (to(';'), 1),
            c => (c.len_utf8(), c.len_utf16()),
        };
        if width > 0 && end.is_none() && shown + width >= max {
            end = Some((at, bold));
        }
        if c == '<' {
            bold = rest.starts_with("<b>");
        }
        shown += width;
        at += len;
    }
    match end {
        Some((at, bold)) if shown > max => format!("{}…{}", &html[..at], if bold { "</b>" } else { "" }),
        _ => html.to_string(),
    }
}

/// Groups that became supergroups while a message was on its way, old and new
/// number, until the settings have the new one (take_moved).
static MOVED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

pub fn take_moved() -> Vec<(String, String)> {
    std::mem::take(&mut *MOVED.lock())
}

/// Why a call was refused, and what Telegram says to do about it.
struct Refused {
    /// In its own words, such as "Bad Request: chat not found".
    why: String,
    /// Too many messages: seconds to wait.
    wait: Option<u64>,
    /// The group is a supergroup now, with this number.
    moved: Option<String>,
}

/// One call of the API: its result.
fn request(api: &str, token: &str, method: &str, body: &Value) -> Result<Value, Refused> {
    // (an error of the connection may have the address in it)
    let refused = |why: String| Refused { why: why.replace(token, "***"), wait: None, moved: None };
    let mut resp = ureq::post(&format!("{api}/bot{token}/{method}"))
        .header("Content-Type", "application/json")
        .config()
        .timeout_global(Some(Duration::from_secs(20)))
        // (a refusal has its reason in the body)
        .http_status_as_error(false)
        // (the token goes nowhere else)
        .max_redirects(0)
        .build()
        .send(body.to_string())
        .map_err(|e| refused(e.to_string()))?;
    let status = resp.status().as_u16();
    let data = resp.body_mut().with_config().limit(1 << 20).read_to_vec().unwrap_or_default();
    let mut v: Value = serde_json::from_slice(&data).unwrap_or(Value::Null);
    if v["ok"] == true {
        return Ok(v["result"].take());
    }
    let mut why: String = v["description"].as_str().map_or_else(|| format!("HTTP {status}"), |d| d.chars().take(200).collect());
    if matches!(status, 401 | 404) {
        why.push_str(" (wrong bot token)");
    }
    let hint = &v["parameters"];
    Err(Refused {
        wait: hint["retry_after"].as_u64(),
        moved: hint["migrate_to_chat_id"].as_i64().map(|id| id.to_string()).filter(|id| chat_ok(id)),
        ..refused(why)
    })
}

/// A chat and the bot that writes to it.
#[derive(Clone, PartialEq)]
pub struct Chat {
    api: String,
    token: String,
    chat: String,
}

impl Chat {
    pub fn of(c: &TelegramChat) -> Chat {
        Chat { api: API.into(), token: c.token.clone(), chat: c.chat.clone() }
    }

    pub fn ok(&self) -> bool {
        token_ok(&self.token) && chat_ok(&self.chat)
    }

    /// Its number or `@name` (for the log).
    pub fn name(&self) -> &str {
        &self.chat
    }

    /// Sends a message: its id. `patient`: too many messages are waited for.
    pub fn send(&mut self, html: &str, patient: bool) -> Result<String, String> {
        let sent = self.call("sendMessage", self.message(html), patient)?;
        sent["message_id"].as_i64().map(|id| id.to_string()).ok_or_else(|| "no message id".into())
    }

    /// The new text of a message it sent.
    pub fn edit(&mut self, id: &str, html: &str) -> Result<(), String> {
        let mut body = self.message(html);
        body["message_id"] = json!(id.parse::<i64>().unwrap_or_default());
        self.call("editMessageText", body, true).map(|_| ())
    }

    fn message(&self, html: &str) -> Value {
        json!({"text": cut(html, MAX_TEXT), "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}})
    }

    /// A call for this chat, made again at most once after the wait Telegram
    /// asks for, and once to the supergroup its group became.
    fn call(&mut self, method: &str, mut body: Value, patient: bool) -> Result<Value, String> {
        let (mut waited, mut moved) = (!patient, false);
        loop {
            body["chat_id"] = self.chat.parse::<i64>().map_or_else(|_| json!(self.chat), |id| json!(id));
            match request(&self.api, &self.token, method, &body) {
                Ok(result) => return Ok(result),
                Err(Refused { moved: Some(id), .. }) if !moved => {
                    log::info!("Telegram: the group {} is the supergroup {id} now", self.chat);
                    MOVED.lock().push((std::mem::replace(&mut self.chat, id.clone()), id));
                    moved = true;
                }
                Err(Refused { wait: Some(s), .. }) if !waited && s <= MAX_WAIT => {
                    std::thread::sleep(Duration::from_secs(s));
                    waited = true;
                }
                Err(r) => return Err(r.why),
            }
        }
    }
}

/// The Bot API on this computer, for tests.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::collections::VecDeque;
    use std::io::{BufRead, Read, Write};
    use std::sync::Arc;

    /// Of no bot (and not taken for a real one by who looks for leaked tokens).
    pub const TOKEN: &str = "123456:example-token_example-token_example";

    type Requests = Arc<Mutex<VecDeque<(String, Value)>>>;
    type Replies = Arc<Mutex<VecDeque<(u16, String, String)>>>;

    /// Keeps the requests (path, body), answers as told, in that order; with
    /// message 1 when not told.
    pub struct Api {
        pub url: String,
        requests: Requests,
        replies: Replies,
    }

    impl Api {
        pub fn start() -> Api {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let (requests, replies) = (Requests::default(), Replies::default());
            let (rq, rp) = (requests.clone(), replies.clone());
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let mut reader = std::io::BufReader::new(&stream);
                    let (mut line, mut len) = (String::new(), 0);
                    let _ = reader.read_line(&mut line);
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                    while !line.trim().is_empty() {
                        line.clear();
                        let _ = reader.read_line(&mut line);
                        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = n.trim().parse().unwrap_or(0);
                        }
                    }
                    let mut body = vec![0u8; len];
                    let _ = reader.read_exact(&mut body);
                    rq.lock().push_back((path, serde_json::from_slice(&body).unwrap_or(Value::Null)));
                    let ok = json!({"ok": true, "result": {"message_id": 1}}).to_string();
                    let (status, headers, reply) = rp.lock().pop_front().unwrap_or((200, String::new(), ok));
                    let _ = (&stream).write_all(
                        format!("HTTP/1.1 {status} X\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{reply}", reply.len())
                            .as_bytes(),
                    );
                    let _ = stream.shutdown(std::net::Shutdown::Both);
                }
            });
            Api { url, requests, replies }
        }

        pub fn chat(&self, chat: &str) -> Chat {
            Chat { api: self.url.clone(), token: TOKEN.into(), chat: chat.into() }
        }

        pub fn reply(&self, status: u16, body: Value) {
            self.replies.lock().push_back((status, String::new(), body.to_string()));
        }

        pub fn redirect(&self, to: &str) {
            self.replies.lock().push_back((302, format!("Location: {to}\r\n"), String::new()));
        }

        /// The next request (waited for: messages go in threads): its method, its body.
        pub fn took(&self) -> (String, Value) {
            for _ in 0..200 {
                if let Some((path, body)) = self.requests.lock().pop_front() {
                    let method = path.strip_prefix(&format!("/bot{TOKEN}/")).expect("the token in the address");
                    return (method.to_string(), body);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            panic!("no request came");
        }

        pub fn left(&self) -> usize {
            self.requests.lock().len()
        }
    }

    /// The log since the first call, as detailed as with --verbose: the lines
    /// about the messages, those of the HTTP client too.
    pub fn logged() -> Vec<String> {
        struct Keep;
        static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
        impl log::Log for Keep {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, r: &log::Record) {
                if ["ureq", "magicdab::telegram", "magicdab::changes"].iter().any(|t| r.target().starts_with(t)) {
                    LINES.lock().push(r.args().to_string());
                }
            }
            fn flush(&self) {}
        }
        if log::set_logger(&Keep).is_ok() {
            log::set_max_level(log::LevelFilter::Debug);
        }
        LINES.lock().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{Api, TOKEN};
    use super::*;

    #[test]
    fn tokens_and_chats_are_checked_before_they_are_used() {
        assert!(token_ok(TOKEN));
        assert!(token_ok(&format!("1234567890:{}", "AbC-9_z".repeat(5))));
        for bad in [
            "",
            ":",
            "123456",
            "123456:",
            "123456:short",
            "bot123456:example-token_example-token_example",
            "123456:example-token_example-token_example/../x",
            "123456:example-token_example-token_example?a=b",
            "123456:example-token_example-token_example#",
            "123456:example-token_example-token@evil.example",
            "123456:example-token_example-token_example%2Fx",
            "123456:example-token_example-token_example x",
            "123456:example-token_example-token_example\n",
            "１２３４５:example-token_example-token_example",
            "@evil.example/123456:example-token_example-token_example",
        ] {
            assert!(!token_ok(bad), "{bad:?}");
        }
        assert!(!token_ok(&format!("123456:{}", "a".repeat(65))));
        for ok in ["1", "123456789", "-123456789", "-1001234567890", "@abcd", "@Example_Channel1"] {
            assert!(chat_ok(ok), "{ok}");
        }
        for bad in ["", "-", "0", "-0", "007", "+1", "1.5", "1e9", "12345678901234567", "@", "@abc", "@1abc", "@a-bcd", "@a b c", "name"] {
            assert!(!chat_ok(bad), "{bad:?}");
        }
        assert!(!chat_ok(&format!("@{}", "a".repeat(33))) && !chat_ok("https://t.me/example") && !chat_ok("@exämple"));
    }

    #[test]
    fn chats_kept_by_their_place_new_ones_by_their_token() {
        let chat = |token: &str, chat: &str, lang: Option<&str>| TelegramChat {
            token: token.into(),
            chat: chat.into(),
            lang: lang.map(String::from),
        };
        let other = "654321:another-token_another-token_another";
        let saved = vec![chat(TOKEN, "-1001234567890", None), chat(TOKEN, "@example", Some("pl"))];
        // the first removed, the second kept with another chat and language, a new one
        let (list, invalid) = chats_from(
            &[
                json!({"id": 1, "token": "", "chat": "-42", "lang": "nl"}),
                json!({"token": format!(" {other} "), "chat": "@News ", "lang": "xx"}),
            ],
            &saved,
        );
        assert!(!invalid);
        assert_eq!(list, vec![chat(TOKEN, "-42", Some("nl")), chat(other, "@News", None)]);
        // what is no token and no chat: the saved one stays, a new one is left out
        let (list, invalid) = chats_from(&[json!({"id": 0, "token": "x", "chat": "y"}), json!({"token": "x", "chat": "-42"})], &saved);
        assert_eq!((list, invalid), (vec![saved[0].clone()], true));
        for half in [json!({"token": other}), json!({"chat": "-42"}), json!({"id": 7, "chat": "-42"})] {
            assert_eq!(chats_from(&[half], &saved), (vec![], true));
        }
        // one never filled in is no mistake; one chat twice counts once; at most MAX_CHATS
        assert_eq!(chats_from(&[json!({"token": "", "chat": "", "lang": "pl"})], &saved), (vec![], false));
        assert_eq!(chats_from(&[json!({"id": 1, "chat": "@example"}), json!({"token": TOKEN, "chat": "@Example"})], &saved).0.len(), 1);
        let many: Vec<_> = (1..9).map(|i| json!({"token": TOKEN, "chat": i.to_string()})).collect();
        assert_eq!(chats_from(&many, &[]).0.len(), MAX_CHATS);
    }

    #[test]
    fn text_from_the_air_is_no_markup_and_no_link() {
        assert_eq!(escape("Radio 1"), "Radio 1");
        assert_eq!(escape("<b>A&B</b>"), "&lt;b&gt;A&amp;B&lt;/\u{2060}b&gt;");
        assert_eq!(escape("&lt;"), "&amp;lt;");
        assert_eq!(escape("<a href=\"tg://user?id=1\">x</a>").matches(['<', '>']).count(), 0);
        // what Telegram would make a link of
        assert_eq!(escape("@name"), "@\u{2060}name");
        assert_eq!(escape("radio.example"), "radio.\u{2060}example");
        assert_eq!(escape("http://192.0.2.1"), "http://\u{2060}192.\u{2060}0.\u{2060}2.\u{2060}1");
        assert_eq!(escape("#tag /cmd $EUR _@_x"), "#\u{2060}tag /\u{2060}cmd $\u{2060}EUR _@\u{2060}_x");
        // the signs alone stay as they are
        assert_eq!(escape("A. B / C # 1 @ $"), "A. B / C # 1 @ $");
        assert_eq!(escape("A\nB\r\u{7}"), "A B  ");
    }

    #[test]
    fn a_long_text_is_cut_outside_of_tags_and_entities() {
        assert_eq!(cut("<b>abc</b> &amp; d", 7), "<b>abc</b> &amp; d");
        assert_eq!(cut("<b>abc</b> &amp; d", 6), "<b>abc</b> &amp;…");
        assert_eq!(cut("<b>abc</b> &amp; d", 5), "<b>abc</b> …");
        assert_eq!(cut("<b>abc</b> &amp; d", 3), "<b>ab…</b>");
        assert_eq!(cut("<b>abc</b>", 3), "<b>abc</b>");
        // (a character outside of the BMP counts as two)
        assert_eq!(cut("🔄🔄🔄", 6), "🔄🔄🔄");
        assert_eq!(cut("🔄🔄🔄", 5), "🔄🔄…");
        let long = format!("<b>{}</b>", "&lt;".repeat(5000));
        let short = cut(&long, MAX_TEXT);
        assert_eq!(short, format!("<b>{}…</b>", "&lt;".repeat(MAX_TEXT - 1)));
        assert_eq!(cut(&short, MAX_TEXT), short);
    }

    #[test]
    fn a_message_and_its_new_text() {
        let api = Api::start();
        api.reply(200, json!({"ok": true, "result": {"message_id": 77}}));
        let mut chat = api.chat("-1001234567890");
        assert_eq!(chat.send("<b>A</b>", true).as_deref(), Ok("77"));
        let mut want =
            json!({"chat_id": -1001234567890i64, "text": "<b>A</b>", "parse_mode": "HTML", "link_preview_options": {"is_disabled": true}});
        assert_eq!(api.took(), ("sendMessage".into(), want.clone()));
        assert_eq!(chat.edit("77", "<b>A</b> B"), Ok(()));
        want["text"] = json!("<b>A</b> B");
        want["message_id"] = json!(77);
        assert_eq!(api.took(), ("editMessageText".into(), want));
        // (a public channel by its name)
        api.chat("@example").send("A", true).unwrap();
        assert_eq!(api.took().1["chat_id"], "@example");
    }

    #[test]
    fn too_many_messages_are_waited_for_once() {
        let flood = |s: u64| json!({"ok": false, "error_code": 429, "description": "Too Many Requests: retry after 1", "parameters": {"retry_after": s}});
        let api = Api::start();
        let t = std::time::Instant::now();
        api.reply(429, flood(1));
        assert!(api.chat("-42").send("A", true).is_ok());
        assert!(t.elapsed() >= Duration::from_secs(1));
        let (first, second) = (api.took(), api.took());
        assert_eq!((first, api.left()), (second, 0));
        // refused again: given up
        api.reply(429, flood(0));
        api.reply(429, flood(0));
        assert_eq!(api.chat("-42").send("A", true), Err("Too Many Requests: retry after 1".into()));
        assert_eq!((api.took().0, api.took().0, api.left()), ("sendMessage".into(), "sendMessage".into(), 0));
        // asked to wait for an hour, or by a test: not at all
        api.reply(429, flood(3600));
        assert!(api.chat("-42").send("A", true).is_err());
        api.reply(429, flood(1));
        assert!(api.chat("-42").send("A", false).is_err());
        assert_eq!((api.took().0, api.took().0, api.left()), ("sendMessage".into(), "sendMessage".into(), 0));
    }

    #[test]
    fn a_group_that_became_a_supergroup_is_followed() {
        let moved = json!({"ok": false, "error_code": 400, "description": "Bad Request: group chat was upgraded to a supergroup chat", "parameters": {"migrate_to_chat_id": -1009876543210i64}});
        let api = Api::start();
        let mut chat = api.chat("-987001");
        api.reply(400, moved.clone());
        assert!(chat.send("A", true).is_ok());
        assert_eq!((api.took().1["chat_id"].clone(), api.took().1["chat_id"].clone()), (json!(-987001), json!(-1009876543210i64)));
        // the next one goes there at once, and the settings learn the number
        assert!(chat.send("B", true).is_ok());
        assert_eq!(api.took().1["chat_id"], json!(-1009876543210i64));
        assert!(take_moved().contains(&("-987001".into(), "-1009876543210".into())));
        // (never in circles)
        api.reply(400, moved.clone());
        api.reply(400, moved);
        assert!(api.chat("-987002").send("A", true).is_err());
        assert_eq!((api.took().0, api.took().0, api.left()), ("sendMessage".into(), "sendMessage".into(), 0));
    }

    #[test]
    fn a_refusal_is_told_in_telegrams_words_and_not_repeated() {
        let api = Api::start();
        for (status, said, told) in [
            (403, "Forbidden: bot was blocked by the user", "Forbidden: bot was blocked by the user"),
            (400, "Bad Request: chat not found", "Bad Request: chat not found"),
            (401, "Unauthorized", "Unauthorized (wrong bot token)"),
        ] {
            api.reply(status, json!({"ok": false, "error_code": status, "description": said}));
            assert_eq!(api.chat("-42").send("A", true), Err(told.into()));
            assert_eq!((api.took().0.as_str(), api.left()), ("sendMessage", 0));
        }
        // (an answer of something in between)
        api.reply(502, json!("<html>"));
        assert_eq!(api.chat("-42").send("A", true), Err("HTTP 502".into()));
    }

    #[test]
    fn the_token_is_in_no_error_and_goes_nowhere_else() {
        // a redirect is not followed
        let (api, other) = (Api::start(), Api::start());
        api.redirect(&format!("{}/bot{TOKEN}/sendMessage", other.url));
        let e = api.chat("-42").send("A", true).unwrap_err();
        assert!(!e.contains(TOKEN), "{e}");
        assert_eq!((api.took().0.as_str(), other.left()), ("sendMessage", 0));
        // an answer that repeats it
        api.reply(400, json!({"ok": false, "description": format!("no such path: /bot{TOKEN}/sendMessage")}));
        assert_eq!(api.chat("-42").send("A", true), Err("no such path: /bot***/sendMessage".into()));
        // no server there, an address that is none (ureq has it in its error)
        let key = TOKEN.split_once(':').unwrap().1;
        for api in ["http://127.0.0.1:1", "http://", "nowhere", "http://bad host"] {
            let e = Chat { api: api.into(), token: TOKEN.into(), chat: "-42".into() }.send("A", true).unwrap_err();
            assert!(!e.is_empty() && !e.contains(key), "{api}: {e}");
        }
        // the settings: no address but Telegram's
        let c = Chat::of(&TelegramChat { token: TOKEN.into(), chat: "-42".into(), lang: None });
        assert_eq!(c.api, "https://api.telegram.org");
        assert!(c.ok() && !Chat { chat: "x".into(), ..c.clone() }.ok() && !Chat { token: "x".into(), ..c }.ok());
    }
}
