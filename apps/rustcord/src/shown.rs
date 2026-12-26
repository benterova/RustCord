//! Where the notifications on screen lead, for a click that comes after
//! RustCord was closed. The desktop then starts RustCord and names the
//! notification in `COSMIC_NOTIFICATION_ID`; what it was about stands in a
//! small file in the session's runtime folder, which is private to the person
//! and gone after they log out. Only Discord's ids are in it, no names or text.

use crate::tray::NotificationTarget;
use discord::model::Id;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// The desktop sets this to the clicked notification's id.
const CLICKED: &str = "COSMIC_NOTIFICATION_ID";

/// The clicked notification this RustCord was started for, with the
/// activation token of the click.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Clicked {
    pub id: Option<u32>,
    pub token: Option<String>,
}

static STARTED_FOR: OnceLock<Clicked> = OnceLock::new();

/// First thing in `main`, before any other thread exists: programs RustCord
/// starts must not take the click for theirs.
pub fn take_click() {
    let id = std::env::var(CLICKED).ok().and_then(|id| id.parse().ok());
    std::env::remove_var(CLICKED);
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    let _ = STARTED_FOR.set(Clicked { id, token });
}

pub fn started_for() -> Clicked {
    STARTED_FOR.get().cloned().unwrap_or_default()
}

fn file() -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty())?;
    Some(PathBuf::from(dir).join("rustcord-notifications"))
}

fn line(id: u32, target: &NotificationTarget) -> String {
    let or_zero = |id: Option<Id>| id.map_or(0, |id| id.0);
    format!("{id} {} {} {}\n", or_zero(target.account), or_zero(target.guild), target.channel.0)
}

fn parse(text: &str) -> HashMap<u32, NotificationTarget> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split(' ');
            let id = words.next()?.parse().ok()?;
            let mut next = || words.next()?.parse::<u64>().ok();
            let (account, guild, channel) = (next()?, next()?, next()?);
            let some = |id: u64| (id != 0).then_some(Id(id));
            Some((id, NotificationTarget { account: some(account), guild: some(guild), channel: some(channel)? }))
        })
        .collect()
}

/// What an earlier RustCord of this session left on screen, or had there once.
/// Read only for an id that the daemon says is RustCord's: a restarted daemon
/// counts from 1 again, and our newest notification with an id replaces it.
fn earlier() -> &'static Mutex<HashMap<u32, NotificationTarget>> {
    static EARLIER: OnceLock<Mutex<HashMap<u32, NotificationTarget>>> = OnceLock::new();
    EARLIER.get_or_init(|| {
        let text = file().and_then(|path| std::fs::read_to_string(path).ok());
        Mutex::new(text.map(|text| parse(&text)).unwrap_or_default())
    })
}

/// Where that one led. It is forgotten: it was clicked.
pub fn take_earlier(id: u32) -> Option<NotificationTarget> {
    earlier().lock().ok()?.remove(&id)
}

fn write(path: &Path, shown: &HashMap<u32, Option<NotificationTarget>>) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let text: String = shown.iter().filter_map(|(id, target)| Some(line(*id, target.as_ref()?))).collect();
    let new = path.with_extension("new");
    let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&new)?;
    file.write_all(text.as_bytes())?;
    std::fs::rename(new, path)
}

/// Keep what is on screen now.
pub fn keep(shown: &HashMap<u32, Option<NotificationTarget>>) {
    if let Some(path) = file() {
        let mut all = shown.clone();
        if let Ok(mut earlier) = earlier().lock() {
            earlier.retain(|id, _| !shown.contains_key(id));
            // (The desktop's list holds 100 at most.)
            while earlier.len() > 100 {
                let Some(&oldest) = earlier.keys().min() else { break };
                earlier.remove(&oldest);
            }
            all.extend(earlier.iter().map(|(&id, &target)| (id, Some(target))));
        }
        if let Err(e) = write(&path, &all) {
            log::warn!("notifications: couldn't keep where they lead ({e})");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targets_survive_in_the_file() {
        let dm = NotificationTarget { account: None, guild: None, channel: Id(7) };
        let server = NotificationTarget { account: Some(Id(1)), guild: Some(Id(2)), channel: Id(u64::MAX) };
        let path = std::env::temp_dir().join(format!("rustcord-shown-{}", std::process::id()));
        write(&path, &HashMap::from([(3, Some(dm)), (4, Some(server)), (5, None)])).unwrap();
        let read = parse(&std::fs::read_to_string(&path).unwrap());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(read, HashMap::from([(3, dm), (4, server)]));
        assert!(parse("x 1 2 3\n4 1\n5 1 2 0\n\n").is_empty());
    }
}
