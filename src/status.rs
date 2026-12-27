//! What programs say they are doing: the Program Status Protocol (OSC 7501), revision 0.4.
//! https://www.superlogical.com/rex/docs/build/program-status

use serde::{Deserialize, Serialize};

/// The answer to a program that asks whether we know this.
pub const REPLY: &str = "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";
/// The most bytes of a report between `ESC ]` and its terminator.
const MAX_REPORT: usize = 4096 - 4;
const MAX_RECORDS: usize = 256;

/// From what matters least to what matters most, for tabs that have several.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum State {
    Idle,
    Working,
    Done,
    Error,
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    id: String,
    pub state: State,
    pub kind: Option<String>,
    pub progress: Option<u8>,
    pub app: Option<String>,
    pub title: Option<String>,
    pub msg: Option<String>,
    /// The user has been there since it was done or failed.
    pub seen: bool,
    /// The process group that was in the foreground.
    group: i32,
}

impl Record {
    pub fn describe(&self) -> String {
        let what = match (self.state, self.kind.as_deref()) {
            (State::Idle, _) => "Ready",
            (State::Working, _) => "Working",
            (State::Done, _) => "Done",
            (State::Error, _) => "Failed",
            (State::Blocked, Some("permission")) => "Needs your approval",
            (State::Blocked, Some("question")) => "Has a question",
            (State::Blocked, Some("auth")) => "Needs you to log in",
            (State::Blocked, _) => "Needs you",
        };
        let title = self.title.as_ref().map_or(String::new(), |t| format!("{t}: "));
        let msg = self.msg.as_ref().map_or(String::new(), |m| format!(": {m}"));
        format!("{title}{what}{msg}")
    }
}

/// All that the programs in a terminal have said, the least recent first.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Records(Vec<Record>);

impl Records {
    /// Take in what came after `7501;`. Returns whether something new deserves the user's attention.
    pub fn report(&mut self, report: &str, group: i32) -> bool {
        let Some((state, mut r)) = parse(report) else { return false };
        let under = |id: &str| r.id.is_empty() || id == r.id || id.strip_prefix(&r.id).is_some_and(|rest| rest.starts_with('/'));
        let Some(state) = state else {
            self.0.retain(|o| !under(&o.id));
            return false;
        };
        r.state = state;
        r.group = group;
        let old = self.0.iter().position(|o| o.id == r.id).map(|i| self.0.remove(i));
        // Saying the same again is no news
        r.seen = old.as_ref().is_some_and(|o| o.seen && o.state == r.state && o.msg == r.msg);
        let news = matches!(state, State::Blocked | State::Done | State::Error)
            && old.is_none_or(|o| (o.state, &o.kind, &o.msg) != (r.state, &r.kind, &r.msg));
        self.0.push(r);
        if self.0.len() > MAX_RECORDS {
            self.0.remove(0);
        }
        news
    }

    /// The programs that were running have ended.
    pub fn ended(&mut self) {
        self.0.retain(|r| matches!(r.state, State::Done | State::Error));
    }

    /// The same, if they ended without a word: `shell` has the terminal back, and it wasn't the one that reported.
    pub fn shell_is_back(&mut self, shell: i32) {
        self.0.retain(|r| r.group == shell || matches!(r.state, State::Done | State::Error));
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn see(&mut self) {
        self.0.iter_mut().for_each(|r| r.seen = true);
    }

    pub fn apps(&self) -> impl Iterator<Item = &str> {
        self.0.iter().filter_map(|r| r.app.as_deref())
    }

    /// The most recent report.
    pub fn latest(&self) -> Option<&Record> {
        self.0.last()
    }

    /// What to show for all of them.
    pub fn main(&self) -> Option<&Record> {
        self.0.iter().filter(|r| !(r.seen && matches!(r.state, State::Done | State::Error))).max_by_key(|r| r.state)
    }
}

/// `None` for the state means to clear. Reports that break a rule are ignored as a whole.
fn parse(report: &str) -> Option<(Option<State>, Record)> {
    if report.len() + "7501;".len() > MAX_REPORT {
        return None;
    }
    let mut r = Record {
        id: String::new(),
        state: State::Idle,
        kind: None,
        progress: None,
        app: None,
        title: None,
        msg: None,
        seen: false,
        group: 0,
    };
    let word = |s: &str, max: usize| (1..=max).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.+-".contains(&b));
    let (mut state, mut kind, mut progress) = (None, None, None);
    for pair in report.split(':') {
        let Some((key, value)) = pair.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim());
        if !value.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.,+/=-".contains(&b)) {
            continue;
        }
        if key.len() > 16 {
            return None;
        }
        match key {
            "state" => state = Some(value),
            "id" => {
                if value.len() > 128 || value.split('/').count() > 8 || !value.split('/').all(|s| word(s, 32)) {
                    return None;
                }
                r.id = value.into();
            }
            "kind" => kind = Some(value).filter(|k| ["permission", "question", "auth"].contains(k)),
            "progress" => {
                progress = value.parse().ok().filter(|n| *n <= 100 && value.bytes().all(|b| b.is_ascii_digit()));
            }
            "app" => r.app = Some(value.to_string()).filter(|v| word(v, 32)),
            "title" => r.title = Some(text(value, 256)?).filter(|t| !t.is_empty()),
            "msg" => r.msg = Some(text(value, 2732)?).filter(|t| !t.is_empty()),
            _ => {}
        }
    }
    let state = match state? {
        "idle" => Some(State::Idle),
        "working" => Some(State::Working),
        "done" => Some(State::Done),
        "blocked" => Some(State::Blocked),
        "error" => Some(State::Error),
        "clear" => None,
        _ => return None,
    };
    if state == Some(State::Blocked) {
        r.kind = kind.map(String::from);
    }
    if matches!(state, Some(State::Blocked | State::Working)) {
        r.progress = progress;
    }
    Some((state, r))
}

/// Decode a text, without the invisible characters that could disguise what it says.
fn text(base64: &str, max: usize) -> Option<String> {
    if base64.len() > max {
        return None;
    }
    let s = String::from_utf8(decode(base64)?).ok()?;
    if s.chars().any(char::is_control) {
        return None;
    }
    let invisible = |c: char| matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}');
    Some(s.chars().filter(|c| !invisible(*c)).collect())
}

fn decode(s: &str) -> Option<Vec<u8>> {
    let data = s.trim_end_matches('=');
    let padding = s.len() - data.len();
    if data.len() % 4 == 1 || (padding > 0 && (padding > 2 || !s.len().is_multiple_of(4))) {
        return None;
    }
    let (mut out, mut bits, mut n) = (vec![], 0u32, 0);
    for b in data.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | v as u32;
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn after(reports: &[&str]) -> Records {
        let mut r = Records::default();
        reports.iter().for_each(|s| {
            r.report(s, 7);
        });
        r
    }
    fn main(reports: &[&str]) -> Option<(State, String)> {
        after(reports).main().map(|r| (r.state, r.describe()))
    }

    #[test]
    fn examples_of_the_specification() {
        let r = after(&["state=blocked:kind=permission:app=terraform:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/"]);
        let m = r.main().unwrap();
        assert_eq!(m.describe(), "Needs your approval: Apply 3 to add, 1 to change, 0 to destroy?");
        assert_eq!(m.app.as_deref(), Some("terraform"));
        let east = "state=working:id=us-east:title=VVMgRWFzdA==:progress=40:msg=UHVzaGluZyBpbWFnZQ==";
        assert_eq!(main(&[east]), Some((State::Working, "US East: Working: Pushing image".into())));
        assert_eq!(after(&[east]).main().unwrap().progress, Some(40));
        let west = "state=blocked:kind=permission:id=eu-west:title=RVUgV2VzdA==:msg=QXBwcm92ZSBkZXBsb3kgdG8gZXUtd2VzdCAocHJvZHVjdGlvbik/";
        assert_eq!(main(&[west, east]).unwrap().0, State::Blocked);
        assert_eq!(after(&[east, west, "state=clear:id=us-east"]).0.len(), 1);
    }

    #[test]
    fn records() {
        // Each report replaces the last one as a whole
        assert_eq!(main(&["state=working:progress=5:msg=aGk=", "state=working"]), Some((State::Working, "Working".into())));
        assert!(after(&["state=working:progress=5", "state=working"]).main().unwrap().progress.is_none());
        let tree = ["state=idle", "state=working:id=a", "state=working:id=a/b", "state=working:id=ab"];
        let left = |clear| after(&[&tree[..], &[clear]].concat()).0.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
        assert_eq!(left("state=clear:id=a"), ["", "ab"]);
        assert!(left("state=clear").is_empty());
        let many: Vec<String> = (0..300).map(|i| format!("state=working:id=n{i}")).collect();
        let r = after(&many.iter().map(|s| s.as_str()).collect::<Vec<_>>());
        assert_eq!((r.0.len(), r.0[0].id.as_str()), (256, "n44"));
    }

    #[test]
    fn what_is_ignored() {
        let msg = |s: &str| format!("state=done:msg={s}");
        let id = |s: &str| format!("state=done:id={s}");
        for bad in [
            "",
            "?",
            "progress=5",
            "state=sleeping",
            "state",
            &msg("a"),
            &msg("aGk=="),
            &msg("CWhp"),
            &msg("wpt4"),
            &msg("/w=="),
            &msg(&"QUFB".repeat(700)),
            &id(""),
            &id("a//b"),
            &id("a/"),
            &id(&"x".repeat(33)),
            &id("a/b/c/d/e/f/g/h/i"),
            &format!("state=done:{}=1", "k".repeat(17)),
            &format!("state=done:x={}", "y".repeat(4096)),
        ] {
            assert_eq!(main(&[bad]), None, "{bad}");
        }
        // Only the pair is
        for fine in
            ["state=done:x=1", "state=done:x", "state=done:x=\u{e9}", " state = done ", "state=idle:state=done", "state=done:kind=auth"]
        {
            assert_eq!(main(&[fine]), Some((State::Done, "Done".into())), "{fine}");
        }
        assert_eq!(after(&["state=working:progress=101"]).0[0].progress, None);
        assert_eq!(after(&["state=working:progress=+5"]).0[0].progress, None);
        // Made to read backwards
        assert_eq!(main(&[&msg("YeKArmI")]), Some((State::Done, "Done: ab".into())));
    }

    #[test]
    fn lifetimes_and_news() {
        let all = ["state=idle:id=i", "state=working:id=w", "state=blocked:id=b", "state=done:id=d", "state=error:id=e"];
        let mut r = after(&all);
        r.shell_is_back(7);
        assert_eq!(r.0.len(), 5, "the shell itself said so");
        r.shell_is_back(8);
        assert_eq!(r.0.iter().map(|r| r.state).collect::<Vec<_>>(), [State::Done, State::Error]);
        r.see();
        assert_eq!(r.main(), None);

        let mut r = Records::default();
        assert!(!r.report("state=working", 7));
        assert!(r.report("state=blocked", 7));
        assert!(!r.report("state=blocked", 7), "only once");
        assert!(r.report("state=done", 7));
        r.see();
        assert!(!r.report("state=done", 7));
        assert_eq!(r.main(), None, "still seen");
        assert!(!r.report("state=idle", 7) && !r.report("state=clear", 7));
    }
}
