// Opening folders and Win+E in QuickSort instead of in Explorer, for the
// whole of this user's Windows, when they ask for it.
//
// Windows looks up what opens a folder in the registry, and this user's part
// of it wins over the computer's. So nothing of Windows itself is changed:
// a few entries are added for this user, and taking them out again gives
// everything back to Explorer.
//
// - Folders and drives ("Directory" and "Drive") are taken over, and not the
//   class above them ("Folder"), which also has places that aren't on any
//   disk: Control Panel and the like stay with Explorer, which can show them.
// - What another program had put there is kept aside and put back afterwards.
// - Only entries that are still ours are taken out. If another program has
//   taken over since, it stays.
// - Only an installed copy does this. If a portable one were moved, folders
//   would not open anywhere. The uninstaller gives them back first.

use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc::Sender,
    thread,
};

use eframe::egui;

use crate::{
    App, fsops::Msg, update,
    win::{self, RegValue},
};

/// Started with this, the app only gives folders back to Explorer and ends.
/// The uninstaller does so (see installer/quicksort.iss).
pub const GIVE_BACK: &str = "--give-folders-back";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Folders open in Explorer, or wherever else the user has them.
    Off,
    On,
    /// This copy can't be used for it, as it isn't installed.
    NotInstalled,
}

/// Where in the registry (of this user) to work; the tests have their own.
struct Places {
    classes: String,
    /// What was there before, one value for each entry replaced.
    aside: String,
}

impl Places {
    fn real() -> Self {
        Self { classes: r"Software\Classes".to_owned(), aside: r"Software\QuickSort\Replaced".to_owned() }
    }
}

/// One thing taken over: the command Windows runs for it, and the values
/// that have to go with it, as (key, value name, text).
struct Entry {
    key: &'static str,
    command: String,
    with: Vec<(&'static str, &'static str, &'static str)>,
}

/// Win+E: what Windows calls opening a new Explorer window.
const WIN_E: &str = r"CLSID\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\shell\opennewwindow\command";

fn entries(exe: &Path) -> Vec<Entry> {
    // Windows' own entries name a piece of Explorer to run instead of the
    // command. An empty name here is what makes the command count.
    const DELEGATE: &str = "DelegateExecute";
    let exe = exe.display();
    let mut all = Vec::new();
    for (shell, open, explore) in [
        (r"Directory\shell", r"Directory\shell\open\command", r"Directory\shell\explore\command"),
        (r"Drive\shell", r"Drive\shell\open\command", r"Drive\shell\explore\command"),
    ] {
        let command = format!("\"{exe}\" \"%1\"");
        // A double-click does what `shell` names, and Windows has "none".
        all.push(Entry { key: open, command: command.clone(), with: vec![(open, DELEGATE, ""), (shell, "", "open")] });
        all.push(Entry { key: explore, command, with: vec![(explore, DELEGATE, "")] });
    }
    all.push(Entry { key: WIN_E, command: format!("\"{exe}\""), with: vec![(WIN_E, DELEGATE, "")] });
    all
}

/// The program a command starts: `"C:\x\quicksort.exe" "%1"` -> its path.
fn program(command: &str) -> &str {
    let command = command.trim_start();
    match command.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or(rest),
        None => command.split(' ').next().unwrap_or(command),
    }
}

impl Places {
    fn key(&self, key: &str) -> String {
        format!(r"{}\{key}", self.classes)
    }

    fn read(&self, key: &str, name: &str) -> Option<RegValue> {
        win::reg_read(&self.key(key), name)
    }

    fn text(&self, key: &str, name: &str) -> Option<String> {
        self.read(key, name).and_then(|value| value.text())
    }

    /// Whether Windows now runs `entry`'s command, from this very program.
    fn is_ours(&self, entry: &Entry) -> bool {
        self.text(entry.key, "").is_some_and(|now| now.eq_ignore_ascii_case(&entry.command))
    }

    fn state(&self, exe: &Path) -> State {
        if entries(exe).iter().all(|entry| self.is_ours(entry)) { State::On } else { State::Off }
    }

    fn turn_on(&self, exe: &Path) -> io::Result<()> {
        for entry in entries(exe) {
            // A QuickSort that was somewhere else is not worth going back to.
            let now = self.text(entry.key, "");
            let from_us = now.as_deref().is_some_and(|now| {
                Path::new(program(now)).file_name().is_some_and(|n| n.eq_ignore_ascii_case("quicksort.exe"))
            });
            if !from_us {
                for (key, name) in values_of(&entry) {
                    if let Some(before) = self.read(key, name) {
                        win::reg_write(&self.aside, &aside_name(key, name), &before)?;
                    }
                }
            }
            for (key, name, text) in &entry.with {
                win::reg_write(&self.key(key), name, &RegValue::from_text(text))?;
            }
            win::reg_write(&self.key(entry.key), "", &RegValue::from_text(&entry.command))?;
        }
        Ok(())
    }

    /// Carries on past what it can't put back, and reports the first problem.
    fn turn_off(&self, exe: &Path) -> io::Result<()> {
        let mut result = Ok(());
        for entry in entries(exe) {
            let ours = self.is_ours(&entry);
            let texts = std::iter::once(entry.command.as_str()).chain(entry.with.iter().map(|(_, _, text)| *text));
            for ((key, name), text) in values_of(&entry).into_iter().zip(texts) {
                let aside = aside_name(key, name);
                if ours && self.text(key, name).is_some_and(|now| now.eq_ignore_ascii_case(text)) {
                    let done = match win::reg_read(&self.aside, &aside) {
                        Some(before) => win::reg_write(&self.key(key), name, &before),
                        None => win::reg_delete_value(&self.key(key), name),
                    };
                    if done.is_err() {
                        result = result.and(done);
                        continue; // Kept aside, to try again.
                    }
                }
                let _ = win::reg_delete_value(&self.aside, &aside);
            }
            // The keys made for it go too, as far up as they are empty.
            for (key, _) in values_of(&entry) {
                win::reg_prune(&self.key(key), &self.classes);
            }
        }
        win::reg_prune(&self.aside, "Software");
        result
    }
}

/// Every value of an entry, as (key, name): the command itself first.
fn values_of(entry: &Entry) -> Vec<(&'static str, &'static str)> {
    std::iter::once((entry.key, "")).chain(entry.with.iter().map(|(key, name, _)| (*key, *name))).collect()
}

/// What a replaced value is called where it is kept: "key|name".
fn aside_name(key: &str, name: &str) -> String {
    format!("{key}|{name}")
}

fn this_program() -> io::Result<PathBuf> {
    std::env::current_exe()
}

/// Give folders and Win+E back to Explorer (see `GIVE_BACK`).
pub fn give_back() {
    if let Ok(exe) = this_program() {
        let _ = Places::real().turn_off(&exe);
        win::associations_changed();
    }
}

/// Find out whether folders open here, on a worker.
pub fn spawn_look(tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let state = match this_program() {
            Ok(exe) if update::is_installed() => Places::real().state(&exe),
            _ => State::NotInstalled,
        };
        let _ = tx.send(Msg::FileManager(state, None));
        ctx.request_repaint();
    });
}

/// Have folders and Win+E open here, or give them back, on a worker.
pub fn spawn_set(on: bool, tx: Sender<Msg>, ctx: egui::Context) {
    thread::spawn(move || {
        let places = Places::real();
        let (state, said) = match this_program() {
            Ok(exe) if update::is_installed() => {
                let done = if on { places.turn_on(&exe) } else { places.turn_off(&exe) };
                if on && done.is_err() {
                    let _ = places.turn_off(&exe); // All of it, or nothing.
                }
                win::associations_changed();
                let said = match (done, on) {
                    (Ok(()), true) => "Folders and Win+E now open in QuickSort".to_owned(),
                    (Ok(()), false) => "Folders and Win+E are back as they were".to_owned(),
                    (Err(e), _) => format!("Could not change what opens folders: {e}"),
                };
                (places.state(&exe), said)
            }
            _ => (State::NotInstalled, "Only an installed QuickSort can open folders for all of Windows".to_owned()),
        };
        let _ = tx.send(Msg::FileManager(state, Some(said)));
        ctx.request_repaint();
    });
}

impl App {
    /// The line for it in the More menu.
    pub(crate) fn file_manager_item(&self, ui: &mut egui::Ui, actions: &mut Vec<crate::actions::Action>) {
        use crate::actions::Action;
        let mut on = self.file_manager == Some(State::On);
        let can = matches!(self.file_manager, Some(State::On | State::Off));
        let clicked = ui
            .add_enabled(can, egui::Checkbox::new(&mut on, "Open folders and Win+E here"))
            .on_hover_text("Use QuickSort instead of Explorer for folders opened anywhere in Windows")
            .on_disabled_hover_text(
                "Install QuickSort with its setup program for this. A portable copy could be moved, and then \
                 folders would not open at all.",
            )
            .changed();
        if clicked {
            actions.push(if on { Action::AskFileManager } else { Action::SetFileManager(false) });
            ui.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A corner of the registry for one test, removed again when dropped.
    struct Corner(String, Places);
    impl Corner {
        fn new(tag: &str) -> Self {
            let root = format!(r"Software\QuickSort-test-{tag}-{}", std::process::id());
            let places = Places { classes: format!(r"{root}\Classes"), aside: format!(r"{root}\Replaced") };
            Self(root, places)
        }
        fn set(&self, key: &str, name: &str, text: &str) {
            win::reg_write(&self.1.key(key), name, &RegValue::from_text(text)).unwrap();
        }
        fn get(&self, key: &str, name: &str) -> Option<String> {
            self.1.text(key, name)
        }
        fn exists(&self, key: &str) -> bool {
            win::reg_exists(&self.1.key(key))
        }
    }
    impl Drop for Corner {
        fn drop(&mut self) {
            win::reg_delete_tree(&self.0);
        }
    }

    const EXE: &str = r"C:\Users\Ren\u{e9}e\Programs\QuickSort\quicksort.exe";

    #[test]
    fn on_and_off_again_leaves_nothing_behind() {
        let c = Corner::new("plain");
        // As on a computer where another program has added to the menu.
        c.set(r"Directory\shell\WizTree\command", "", "wiztree");
        let exe = Path::new(EXE);
        assert_eq!(c.1.state(exe), State::Off);

        c.1.turn_on(exe).unwrap();
        assert_eq!(c.1.state(exe), State::On);
        assert_eq!(c.get(r"Directory\shell\open\command", ""), Some(format!("\"{EXE}\" \"%1\"")));
        assert_eq!(c.get(r"Directory\shell", "").as_deref(), Some("open"));
        assert_eq!(c.get(r"Drive\shell\explore\command", ""), Some(format!("\"{EXE}\" \"%1\"")));
        assert_eq!(c.get(WIN_E, ""), Some(format!("\"{EXE}\"")));
        assert_eq!(c.get(WIN_E, "DelegateExecute").as_deref(), Some(""));
        assert!(!c.exists("Folder"), "places that aren't folders stay with Explorer");

        c.1.turn_off(exe).unwrap();
        assert_eq!(c.1.state(exe), State::Off);
        assert_eq!(c.get(r"Directory\shell", ""), None);
        assert!(!c.exists(r"Directory\shell\open") && !c.exists(r"Directory\shell\explore"));
        assert!(!c.exists("Drive") && !c.exists("CLSID"));
        assert_eq!(c.get(r"Directory\shell\WizTree\command", "").as_deref(), Some("wiztree"));
        assert!(!win::reg_exists(&c.1.aside));
    }

    #[test]
    fn what_another_program_had_comes_back_exactly() {
        let c = Corner::new("before");
        let other = RegValue { kind: 2, data: RegValue::from_text(r#""%LOCALAPPDATA%\Files\Files.exe" "%1""#).data };
        win::reg_write(&c.1.key(r"Directory\shell\open\command"), "", &other).unwrap();
        c.set(r"Directory\shell", "", "openinfiles");
        c.set(WIN_E, "", "files.exe");
        let exe = Path::new(EXE);
        c.1.turn_on(exe).unwrap();
        c.1.turn_on(exe).unwrap(); // Twice doesn't lose what was before the first.
        assert_eq!(c.1.state(exe), State::On);
        c.1.turn_off(exe).unwrap();
        assert_eq!(c.1.read(r"Directory\shell\open\command", ""), Some(other), "with its kind");
        assert_eq!(c.get(r"Directory\shell\open\command", "DelegateExecute"), None);
        assert_eq!(c.get(r"Directory\shell", "").as_deref(), Some("openinfiles"));
        assert_eq!(c.get(WIN_E, "").as_deref(), Some("files.exe"));
    }

    #[test]
    fn a_program_that_took_over_later_stays() {
        let c = Corner::new("later");
        let exe = Path::new(EXE);
        c.1.turn_on(exe).unwrap();
        c.set(r"Directory\shell\open\command", "", "later.exe \"%1\"");
        c.set(r"Drive\shell", "", "openinlater");
        assert_eq!(c.1.state(exe), State::Off);
        c.1.turn_off(exe).unwrap();
        assert_eq!(c.get(r"Directory\shell\open\command", "").as_deref(), Some("later.exe \"%1\""));
        assert_eq!(c.get(r"Directory\shell", "").as_deref(), Some("open"), "it goes with that command");
        assert_eq!(c.get(r"Drive\shell", "").as_deref(), Some("openinlater"));
        assert!(!c.exists("CLSID"), "the rest is given back");
    }

    #[test]
    fn a_copy_in_another_folder_takes_over_from_the_old_one() {
        let c = Corner::new("moved");
        let (old, new) = (Path::new(r"C:\Old\QuickSort.exe"), Path::new(EXE));
        c.1.turn_on(old).unwrap();
        assert_eq!(c.1.state(new), State::Off);
        c.1.turn_off(new).unwrap();
        assert_eq!(c.1.state(old), State::On, "not this copy's to give back");
        c.1.turn_on(new).unwrap();
        c.1.turn_off(new).unwrap();
        assert!(!c.exists("Directory") && !c.exists("Drive"), "the old copy doesn't come back");
    }

    #[test]
    fn the_program_is_read_out_of_a_command() {
        assert_eq!(program(r#""C:\a b\x.exe" "%1""#), r"C:\a b\x.exe");
        assert_eq!(program(r"C:\x.exe %1"), r"C:\x.exe");
        assert_eq!(program(""), "");
    }
}
