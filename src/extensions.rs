//! What other programs add to the settings: Windows Terminal's "JSON fragment extensions".
//!
//! Each program has a folder of its own with JSON files in it. Those can add profiles, color schemes and
//! actions, and change profiles that are there already. The user's own settings always win over them.

use crate::settings::{self, Scheme, merge};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Windows Terminal's namespace for profiles from fragments, so that ids worked out for it are right here too.
const NAMESPACE: Uuid = uuid::uuid!("f65ddb7e-706b-4499-8a50-40313caf510a");

/// Everything one program adds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extension {
    /// The name of its folder.
    pub source: String,
    /// New profiles, by guid.
    pub profiles: Vec<(String, Value)>,
    /// Changes to profiles, by the guid of the one to change.
    pub updates: Vec<(String, Value)>,
    pub schemes: Vec<Scheme>,
    pub actions: Vec<Value>,
    /// What was wrong in its files. The user can't do much about that, so it isn't a warning.
    pub problems: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Extensions(pub Vec<Extension>);

/// Where to look, the user's own folder first.
pub fn dirs() -> Vec<PathBuf> {
    if let Some(d) = std::env::var_os("SASHLIGHT_CONFIG_DIR") {
        return vec![PathBuf::from(d).join("fragments")];
    }
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty());
    let own = var("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| settings::home().join(".local/share"));
    let usual = if cfg!(target_os = "macos") { "/opt/homebrew/share:/usr/local/share:/usr/share" } else { "/usr/local/share:/usr/share" };
    let shared = var("XDG_DATA_DIRS").unwrap_or_else(|| usual.into());
    let mut out: Vec<PathBuf> = vec![];
    for d in std::iter::once(own).chain(std::env::split_paths(&shared)) {
        let d = d.join("sashlight/fragments");
        if d.is_absolute() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// The id of a profile that doesn't come with one.
fn guid_for(source: &str, name: &str) -> String {
    let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
    format!("{{{}}}", Uuid::new_v5(&Uuid::new_v5(&NAMESPACE, &utf16(source)), &utf16(name)))
}

/// Write a guid the way settings.json does.
fn tidy(guid: &str) -> String {
    Uuid::parse_str(guid.trim()).map_or_else(|_| guid.into(), |u| format!("{{{u}}}"))
}

/// Media comes with the fragment, in the same folder. For Windows Terminal, web addresses and
/// `ms-appx://` ones stand for the file of that name there.
fn media(dir: &Path, v: &mut Value) {
    match v {
        Value::String(s) => {
            let file = match s.split_once("://") {
                Some(("file", path)) => path.to_string(),
                Some((_, rest)) => rest.split(['?', '#']).next().unwrap_or("").rsplit('/').next().unwrap_or("").into(),
                None if s.starts_with(['~', '$']) => return,
                None => s.clone(),
            };
            // An absolute path stays what it is
            *s = dir.join(file).to_string_lossy().into();
        }
        Value::Array(a) => a.iter_mut().for_each(|v| media(dir, v)),
        _ => {}
    }
}

fn resolve_media(dir: &Path, p: &mut Map<String, Value>) {
    if let Some(i) = p.get_mut("icon").filter(|i| i.as_str().is_some_and(crate::icon::is_file)) {
        media(dir, i);
    }
    for k in ["backgroundImage", "experimental.pixelShaderPath", "experimental.pixelShaderImagePath"] {
        if let Some(b) = p.get_mut(k).filter(|b| *b != "" && *b != "desktopWallpaper") {
            media(dir, b);
        }
    }
    if let Some(b) = p.get_mut("bellSound") {
        media(dir, b);
    }
    if let Some(Value::Object(u)) = p.get_mut("unfocusedAppearance") {
        resolve_media(dir, u);
    }
}

impl Extension {
    fn read(&mut self, dir: &Path, file: &str, text: &str) {
        let mut problem = |p: String| self.problems.push(format!("{file}: {p}"));
        let json = match settings::parse_jsonc(text.trim_start_matches('\u{feff}')) {
            Ok(v) if v.is_object() => v,
            Ok(_) => return problem("this isn't a JSON object".into()),
            Err(e) => return problem(e),
        };
        for s in settings::arr(&json, "schemes") {
            match Scheme::from_json(s) {
                Ok(s) => self.schemes.push(s),
                Err(e) => problem(e),
            }
        }
        for a in settings::arr(&json, "actions") {
            match crate::actions::check(a) {
                Ok(()) => self.actions.push(a.clone()),
                Err(e) => problem(e),
            }
        }
        let list = json["profiles"].as_array().or_else(|| json["profiles"]["list"].as_array());
        for p in list.into_iter().flatten() {
            let Some(mut p) = p.as_object().cloned() else {
                problem("a profile isn't an object".into());
                continue;
            };
            let mut take = |k: &str| p.remove(k).and_then(|v| v.as_str().map(String::from)).filter(|v| !v.is_empty());
            let (guid, updates) = (take("guid"), take("updates"));
            take("source");
            let name = p.get("name").and_then(Value::as_str).unwrap_or("").to_string();
            let what = match &updates {
                Some(u) => format!("the changes to profile {u}"),
                None if name.is_empty() => {
                    problem("a profile has neither a \"name\" nor \"updates\"".into());
                    continue;
                }
                None => format!("profile \"{name}\""),
            };
            let mut bad = vec![];
            settings::rename_in_profile(&mut p);
            settings::clean_profile(&mut p, &what, &mut bad);
            bad.into_iter().for_each(&mut problem);
            resolve_media(dir, &mut p);
            match updates {
                Some(u) => self.updates.push((tidy(&u), p.into())),
                None => self.profiles.push((guid.map_or_else(|| guid_for(&self.source, &name), |g| tidy(&g)), p.into())),
            }
        }
    }
}

impl Extensions {
    pub fn load() -> Self {
        Self::from_dirs(&dirs())
    }

    pub fn from_dirs(dirs: &[PathBuf]) -> Self {
        let list = |d: &Path| {
            let mut all: Vec<PathBuf> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
            all.retain(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')));
            all.sort();
            all
        };
        let mut out: Vec<Extension> = vec![];
        for app in dirs.iter().flat_map(|d| list(d)).filter(|p| p.is_dir()) {
            let source = app.file_name().unwrap_or_default().to_string_lossy().to_string();
            let files: Vec<PathBuf> =
                list(&app).into_iter().filter(|f| f.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"))).collect();
            if files.is_empty() {
                continue;
            }
            let i = out.iter().position(|e| e.source == source).unwrap_or_else(|| {
                out.push(Extension { source, ..Default::default() });
                out.len() - 1
            });
            for f in files {
                let name = f.file_name().unwrap_or_default().to_string_lossy().to_string();
                match std::fs::read_to_string(&f) {
                    Ok(t) => out[i].read(&app, &name, &t),
                    Err(e) => out[i].problems.push(format!("{name}: {e}")),
                }
            }
        }
        Extensions(out)
    }

    /// The ones that aren't in `disabledProfileSources`.
    pub fn enabled<'a>(&'a self, off: &'a [String]) -> impl DoubleEndedIterator<Item = &'a Extension> {
        self.0.iter().filter(move |e| !off.contains(&e.source))
    }

    /// The id of a profile in settings.json. Without a guid, its name and source may tell.
    pub fn guid_of(&self, item: &Value) -> Option<String> {
        let s = |k: &str| item.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
        s("guid").map(String::from).or_else(|| {
            let id = guid_for(s("source")?, s("name")?);
            self.0.iter().flat_map(|e| &e.profiles).any(|(g, _)| *g == id).then_some(id)
        })
    }

    /// Whether the profile with this id comes from an extension that is there and enabled.
    pub fn provides(&self, guid: &str, off: &[String]) -> bool {
        self.enabled(off).flat_map(|e| &e.profiles).any(|(g, _)| g.eq_ignore_ascii_case(guid))
    }

    /// What extensions say about the profile with this id.
    pub fn layer(&self, guid: &str, off: &[String]) -> Value {
        let mut out = json!({});
        // The first to add a profile knows best, and the last to change it has the last word
        let added = self.enabled(off).rev().flat_map(|e| e.profiles.iter().rev());
        for (g, v) in added.chain(self.enabled(off).flat_map(|e| &e.updates)) {
            if g.eq_ignore_ascii_case(guid) {
                merge(&mut out, v);
            }
        }
        out
    }

    /// The entries for settings.json that stand for new profiles. The rest stays in the fragment.
    pub fn entries(&self, off: &[String]) -> Vec<Value> {
        let mut out: Vec<Value> = vec![];
        for e in self.enabled(off) {
            for (g, p) in &e.profiles {
                if !out.iter().any(|o| o["guid"] == g.as_str()) {
                    let hidden = p.get("hidden").and_then(Value::as_bool).unwrap_or(false);
                    out.push(json!({ "guid": g, "name": p["name"], "source": e.source, "hidden": hidden }));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Body;
    use crate::settings::Settings;
    use std::sync::Arc;

    const COLORS: &str = r##""black":"#000000","red":"#010101","green":"#020202","yellow":"#030303","blue":"#040404","purple":"#050505",
        "cyan":"#060606","white":"#070707","brightBlack":"#080808","brightRed":"#090909","brightGreen":"#0a0a0a","brightYellow":"#0b0b0b",
        "brightBlue":"#0c0c0c","brightPurple":"#0d0d0d","brightCyan":"#0e0e0e","brightWhite":"#0f0f0f""##;

    fn write(root: &Path, files: &[(&str, &str)]) {
        for (f, t) in files {
            let f = root.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).unwrap();
        }
    }
    fn read(files: &[(&str, &str)]) -> (Arc<Extensions>, tempfile::TempDir) {
        let d = tempfile::tempdir().unwrap();
        write(d.path(), files);
        (Arc::new(Extensions::from_dirs(&[d.path().into()])), d)
    }
    fn with(x: &Arc<Extensions>, user: Value) -> Settings {
        Settings::from_text_with("/x".into(), user.to_string(), x.clone())
    }

    #[test]
    fn ids_are_the_same_as_in_windows_terminal() {
        // The example in Microsoft's documentation
        assert_eq!(guid_for("Git", "Git Bash"), "{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}");
        assert_eq!(tidy("2ECE5BFE-50ED-5F3A-AB87-5CD4BAAFED2B"), "{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}");
    }

    #[test]
    fn profiles_layer_between_the_defaults_and_the_user() {
        let (x, _d) = read(&[
            (
                "Git/a.json",
                r#"{ "profiles": [ { "name": "Git Bash", "commandline": "git-bash", "opacity": 70, "historySize": 7, "font": { "size": 20 } } ] }"#,
            ),
            (
                "Other/b.json",
                r#"{ "profiles": { "list": [ { "updates": "{2ECE5BFE-50ed-5f3a-ab87-5cd4baafed2b}", "historySize": 8 }, { "updates": "{1}", "opacity": 30, "cursorHeight": 40 } ] } }"#,
            ),
        ]);
        assert_eq!(x.0.iter().map(|e| e.problems.len()).sum::<usize>(), 0, "{x:?}");
        let mut list = vec![json!({ "guid": "{1}", "name": "Mine", "opacity": 50 })];
        list.extend(x.entries(&[]));
        list[1]["font"] = json!({ "face": "X" });
        let user = json!({ "profiles": { "defaults": { "opacity": 90, "historySize": 1, "snapOnInput": false }, "list": list } });
        let s = with(&x, user.clone());
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        let (mine, git) = (&s.profiles[0], &s.profiles[1]);
        assert_eq!((mine.opacity, mine.cursor_height, mine.history_size), (50.0, 40, 1));
        assert_eq!((git.name.as_str(), git.commandline.as_deref(), git.source.as_deref()), ("Git Bash", Some("git-bash"), Some("Git")));
        assert_eq!((git.opacity, git.history_size, git.snap_on_input), (70.0, 8, false));
        assert_eq!((git.font.size, git.font.face.as_str()), (20.0, "X"));

        // Without a guid, the name and source are enough
        let s = with(&x, json!({ "profiles": [ { "name": "Git Bash", "source": "Git" } ] }));
        assert_eq!((s.profiles[0].guid.as_str(), s.profiles[0].opacity), ("{2ece5bfe-50ed-5f3a-ab87-5cd4baafed2b}", 70.0));

        // Turned off, its profile goes from the menu but stays in the file, and it changes nothing
        let mut off = user;
        off["disabledProfileSources"] = json!(["Git", "Other"]);
        let s = with(&x, off);
        assert!(s.profiles[1].orphaned && s.profiles[1].hidden);
        assert_eq!((s.profiles[0].cursor_height, s.visible_profiles().count()), (25, 1));
    }

    #[test]
    fn profiles_of_a_removed_program_are_hidden() {
        let x = Arc::new(Extensions::default());
        let s = with(
            &x,
            json!({ "profiles": [ { "name": "Shell", "source": "Sashlight.Shells" }, { "name": "Gone", "source": "Git" },
                { "name": "Works", "source": "Mine", "commandline": "sh" } ] }),
        );
        assert_eq!(s.visible_profiles().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Shell", "Works"]);
        assert!(s.profiles[1].orphaned);
    }

    #[test]
    fn schemes_and_actions() {
        let scheme = |name: &str| format!("{{ \"name\": \"{name}\", {COLORS} }}");
        let file = format!(
            r#"{{ "schemes": [ {}, {}, {} ], "actions": [
                {{ "command": {{ "action": "sendInput", "input": "hi" }}, "name": "Say hi", "keys": "ctrl+shift+t" }},
                {{ "command": "find", "id": "Terminal.CopyToClipboard" }},
                {{ "command": {{ "action": "newTab", "profile": "${{profile.name}}" }}, "iterateOn": "profiles", "name": "Go ${{profile.name}}" }} ],
              "keybindings": [ {{ "id": "Terminal.FindText", "keys": "ctrl+shift+t" }} ] }}"#,
            scheme("New"),
            scheme("Campbell"),
            scheme("Mine")
        );
        let (x, _d) = read(&[("App/a.json", &file)]);
        assert_eq!(x.0[0].problems, Vec::<String>::new());
        let mut mine: Value = serde_json::from_str(&scheme("Mine")).unwrap();
        mine["black"] = json!("#abcdef");
        let s = with(
            &x,
            json!({ "schemes": [mine], "profiles": [ { "name": "A", "colorScheme": "New" }, { "name": "B" } ],
                "keybindings": [ { "id": "App.{\"action\":\"sendInput\",\"input\":\"hi\"}", "keys": "ctrl+alt+h" } ] }),
        );
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        assert_eq!(s.scheme("New").table[1].hex(), "#010101");
        assert_ne!(s.scheme("Campbell").table[1].hex(), "#010101");
        assert_eq!(s.scheme("Mine").table[0].hex(), "#ABCDEF");
        let names: Vec<&str> = s.actions.commands.iter().map(|c| c.name.as_str()).collect();
        for n in ["Say hi", "Go A", "Go B"] {
            assert!(names.contains(&n), "{n}: {names:?}");
        }
        let run = |k: &str| {
            let c = crate::actions::Chord::parse(k).unwrap();
            match &s.actions.lookup(c.mods, &[c.key]).unwrap().body {
                Body::Run(a) => a.name.clone(),
                _ => panic!(),
            }
        };
        // No keys from an extension, but the user can give it some
        assert_ne!(run("ctrl+shift+t"), "sendInput");
        assert_ne!(run("ctrl+shift+t"), "find");
        assert_eq!(run("ctrl+alt+h"), "sendInput");
        let copy = s.actions.commands.iter().find(|c| c.id == "Terminal.CopyToClipboard").unwrap();
        assert!(matches!(&copy.body, Body::Run(a) if a.name == "copy" || a.name == "copyToClipboard"), "{:?}", copy.name);
    }

    #[test]
    fn media_is_looked_up_next_to_the_fragment() {
        let (x, d) = read(&[(
            "App/a.json",
            r#"{ "profiles": [
                { "name": "a", "icon": "a.png", "experimental.pixelShaderPath": "a.hlsl", "backgroundImage": "https://example.com/x/b.png?v=1", "unfocusedAppearance": { "backgroundImage": "ms-appx://App/c.png" } },
                { "name": "b", "icon": "🐚", "backgroundImage": "/usr/share/b.png", "bellSound": ["d.oga"] },
                { "name": "c", "icon": "~/c.png", "backgroundImage": "desktopWallpaper" } ] }"#,
        )]);
        let at = |f: &str| json!(d.path().join("App").join(f).to_string_lossy());
        let p: Vec<&Value> = x.0[0].profiles.iter().map(|p| &p.1).collect();
        assert_eq!((&p[0]["icon"], &p[0]["backgroundImage"]), (&at("a.png"), &at("b.png")));
        assert_eq!(p[0]["experimental.pixelShaderPath"], at("a.hlsl"));
        assert_eq!(p[0]["unfocusedAppearance"]["backgroundImage"], at("c.png"));
        assert_eq!((&p[1]["icon"], &p[1]["backgroundImage"]), (&json!("🐚"), &json!("/usr/share/b.png")));
        assert_eq!(p[1]["bellSound"][0], at("d.oga"));
        assert_eq!((&p[2]["icon"], &p[2]["backgroundImage"]), (&json!("~/c.png"), &json!("desktopWallpaper")));
    }

    #[test]
    fn mistakes_cost_only_what_they_are_in() {
        let (x, _d) = read(&[
            ("App/broken.json", "{ nope"),
            ("App/list.json", "[]"),
            (
                "App/ok.json",
                "\u{feff}{ \"profiles\": [ { \"commandline\": \"x\" }, 5, { \"name\": \"ok\", \"cursorShape\": \"blob\", \"historySize\": 5, \"icon\": null } ], \"schemes\": [ { \"name\": \"half\" } ], \"actions\": [ { \"command\": \"flyToMoon\" } ] }",
            ),
            ("App/notes.txt", "hello"),
            ("Empty/readme.md", ""),
            (".hidden/a.json", "{}"),
        ]);
        assert_eq!(x.0.len(), 1);
        assert_eq!(x.0[0].problems.len(), 7, "{:#?}", x.0[0].problems);
        assert!(x.0[0].schemes.is_empty() && x.0[0].actions.is_empty());
        let s = with(&x, json!({ "profiles": x.entries(&[]) }));
        assert_eq!(s.warnings, Vec::<String>::new());
        assert_eq!((s.profiles.len(), s.profiles[0].history_size), (1, 5));
    }

    #[test]
    fn the_users_folder_comes_first() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(a.path(), &[("App/a.json", r#"{ "profiles": [ { "name": "p", "historySize": 1 } ] }"#)]);
        write(b.path(), &[("App/a.json", r#"{ "profiles": [ { "name": "p", "historySize": 2, "opacity": 40 } ] }"#)]);
        let x = Extensions::from_dirs(&[a.path().into(), b.path().join("missing"), b.path().into()]);
        assert_eq!((x.0.len(), x.entries(&[]).len()), (1, 1));
        let l = x.layer(x.entries(&[])[0]["guid"].as_str().unwrap(), &[]);
        assert_eq!((&l["historySize"], &l["opacity"]), (&json!(1), &json!(40)));
    }
}
