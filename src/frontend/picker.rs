//! Picking a game: the settings file (~/.mode7/config.json, which says where your games
//! are), `mode7 romdir`, and the little menu `mode7 play` shows when you don't name a game.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

/// Where games are when the settings file doesn't say.
fn default_rom_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).unwrap_or_else(|| ".".into());
    PathBuf::from(home).join("Games").join("SNES")
}

fn config_path() -> PathBuf { super::mode7_home().join("config.json") }

/// Mode7's settings. (Just one so far.)
pub struct Config {
    pub rom_dir: PathBuf,
}

impl Config {
    /// Read ~/.mode7/config.json (anything missing or broken gets the default).
    pub fn load() -> Config {
        let text = std::fs::read_to_string(config_path()).unwrap_or_default();
        let rom_dir = json_string(&text, "rom_dir").map(PathBuf::from).unwrap_or_else(default_rom_dir);
        Config { rom_dir }
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = config_path();
        if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
        let text = format!("{{\n  \"rom_dir\": \"{}\"\n}}\n", json_escape(&self.rom_dir.to_string_lossy()));
        std::fs::write(path, text)
    }
}

/// Find `"key": "value"` in a JSON file and return the value. (A whole JSON reader would
/// be overkill for one setting.)
fn json_string(text: &str, key: &str) -> Option<String> {
    let at = text.find(&format!("\"{key}\""))? + key.len() + 2;
    let rest = text[at..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => out.push(other), // \\ \" \/
            },
            c => out.push(c),
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    s.chars().flat_map(|c| match c {
        '"' => vec!['\\', '"'],
        '\\' => vec!['\\', '\\'],
        '\n' => vec!['\\', 'n'],
        c => vec![c],
    }).collect()
}

/// `mode7 romdir` shows where Mode7 looks for games; `mode7 romdir <folder>` changes it.
pub fn romdir_command(args: &[String]) {
    let mut config = Config::load();
    match args.first() {
        None => {
            println!("{}", config.rom_dir.display());
            if !config.rom_dir.is_dir() { println!("(that folder doesn't exist yet)"); }
        }
        Some(dir) => {
            let dir = PathBuf::from(dir);
            let dir = std::fs::canonicalize(&dir).map(strip_verbatim).unwrap_or(dir);
            if !dir.is_dir() { eprintln!("[mode7] warning: {} isn't a folder (saved anyway)", dir.display()); }
            config.rom_dir = dir;
            match config.save() {
                Ok(()) => println!("[mode7] games folder is now {}", config.rom_dir.display()),
                Err(e) => { eprintln!("couldn't save {}: {e}", config_path().display()); std::process::exit(1); }
            }
        }
    }
}

/// Windows' "canonical" paths start with \\?\, which looks scary: take it off.
fn strip_verbatim(p: PathBuf) -> PathBuf {
    match p.to_str().and_then(|s| s.strip_prefix(r"\\?\")) {
        Some(rest) => PathBuf::from(rest),
        None => p,
    }
}

/// Every SNES game file in `dir` (and folders inside it, two levels deep), sorted by name.
pub fn find_games(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: u32, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                if depth < 2 { walk(&path, depth + 1, out); }
            } else if path.extension().and_then(|x| x.to_str()).is_some_and(|x| matches!(x.to_ascii_lowercase().as_str(), "sfc" | "smc")) {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, 0, &mut out);
    out.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    out
}

/// The menu: list the games, and let the player type a number (or part of a name to
/// narrow the list down). None = they didn't pick one.
pub fn pick_game() -> Option<PathBuf> {
    let config = Config::load();
    let games = find_games(&config.rom_dir);
    if games.is_empty() {
        eprintln!("[mode7] no games (.sfc or .smc files) in {}", config.rom_dir.display());
        eprintln!("        put some there, or point Mode7 at your games folder:  mode7 romdir <folder>");
        return None;
    }
    let stdin = std::io::stdin();
    let mut filter = String::new();
    loop {
        let shown: Vec<&PathBuf> = games.iter().filter(|g| name_of(g).to_lowercase().contains(&filter)).collect();
        println!();
        if shown.is_empty() { println!("  (no games have \"{filter}\" in their name)"); }
        for (i, g) in shown.iter().enumerate() { println!("  {:3}  {}", i + 1, name_of(g)); }
        print!("\nwhich game? type its number, or part of its name to search (Enter on its own quits): ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line).ok()? == 0 { return None; } // no keyboard (end of input)
        let line = line.trim();
        if line.is_empty() { return None; }
        if let Ok(n) = line.parse::<usize>() {
            if let Some(g) = n.checked_sub(1).and_then(|i| shown.get(i)) { return Some((*g).clone()); }
            println!("  there's no game number {n}");
            continue;
        }
        filter = line.to_lowercase();
    }
}

fn name_of(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_and_writes_the_setting() {
        let text = format!("{{\n  \"rom_dir\": \"{}\"\n}}\n", json_escape(r#"C:\Games\SNES "best""#));
        assert_eq!(json_string(&text, "rom_dir").as_deref(), Some(r#"C:\Games\SNES "best""#));
        assert_eq!(json_string(r#"{"rom_dir" : "a\u0041b"}"#, "rom_dir").as_deref(), Some("aAb"));
        assert_eq!(json_string("{}", "rom_dir"), None);
    }

    #[test]
    fn finds_games_in_folders() {
        let dir = std::env::temp_dir().join(format!("mode7-picker-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("RPGs")).unwrap();
        for f in ["Zelda.sfc", "readme.txt", "RPGs/Chrono Trigger.SMC"] { std::fs::write(dir.join(f), b"").unwrap(); }
        let names: Vec<String> = find_games(&dir).iter().map(|p| name_of(p)).collect();
        assert_eq!(names, ["Chrono Trigger", "Zelda"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
