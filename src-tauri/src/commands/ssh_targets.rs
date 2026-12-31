//! What the model is told about ssh: the hosts the user has set up, by name
//! only. Without it a model guesses addresses, names key files (which the
//! command guard blocks) or asks the user to load keys by hand.

/// More names than this say nothing useful to a model.
const MAX_NAMES: usize = 30;

/// The host names of an ssh config: what stands after `Host`, without
/// patterns. Nothing else of the file is read out — no address, no user, no
/// key.
pub fn names(config: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for line in config.lines() {
        let line = line.trim();
        let Some((keyword, rest)) = line.split_once(|c: char| c.is_whitespace() || c == '=') else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("host") {
            continue;
        }
        for name in rest.split(|c: char| c.is_whitespace() || c == '=') {
            let plain = !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
            if plain && !found.iter().any(|n| n == name) && found.len() < MAX_NAMES {
                found.push(name.to_string());
            }
        }
    }
    found
}

/// The names in the user's own ssh config, with the files it pulls in; none
/// when there is no config.
pub fn configured() -> Vec<String> {
    let Some(dir) = crate::paths::home_dir().map(|home| home.join(".ssh")) else {
        return Vec::new();
    };
    let Ok(mut text) = std::fs::read_to_string(dir.join("config")) else {
        return Vec::new();
    };
    for file in included(&text, &dir) {
        if let Ok(more) = std::fs::read_to_string(file) {
            text.push('\n');
            text.push_str(&more);
        }
    }
    names(&text)
}

/// The files an ssh config pulls in with `Include` (hosts kept in
/// `config.d/`), as far as they lie in the ssh folder itself: a name or a
/// `*` pattern, relative to the folder or written `~/.ssh/…`. One level
/// deep; nothing outside the folder is opened.
fn included(config: &str, dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    /// More files than this are no config a person keeps by hand.
    const MAX_FILES: usize = 20;
    let wild = |text: &str| text.contains(['*', '?']);
    let mut files = Vec::new();
    for line in config.lines() {
        let Some((keyword, rest)) = line
            .trim()
            .split_once(|c: char| c.is_whitespace() || c == '=')
        else {
            continue;
        };
        if !keyword.eq_ignore_ascii_case("include") {
            continue;
        }
        for pattern in rest.split_whitespace() {
            let pattern = pattern.trim_matches('"');
            let pattern = pattern.strip_prefix("~/.ssh/").unwrap_or(pattern);
            let path = std::path::Path::new(pattern);
            let inside = path
                .components()
                .all(|part| matches!(part, std::path::Component::Normal(_)));
            let (Some(name), true) = (path.file_name().and_then(|n| n.to_str()), inside) else {
                continue;
            };
            let folder = path.parent().unwrap_or(std::path::Path::new(""));
            if pattern.starts_with('~') || wild(&folder.to_string_lossy()) {
                continue;
            }
            let folder = dir.join(folder);
            if !wild(name) {
                files.push(folder.join(name));
                continue;
            }
            let mut found: Vec<std::path::PathBuf> = std::fs::read_dir(&folder)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|entry| name_matches(name, &entry.file_name().to_string_lossy()))
                .map(|entry| entry.path())
                .collect();
            found.sort();
            files.extend(found);
        }
    }
    files.truncate(MAX_FILES);
    files
}

/// `*` and `?` in a file name pattern.
fn name_matches(pattern: &str, name: &str) -> bool {
    fn matches(p: &[char], n: &[char]) -> bool {
        match p.split_first() {
            None => n.is_empty(),
            Some(('*', rest)) => (0..=n.len()).any(|skip| matches(rest, &n[skip..])),
            Some(('?', rest)) => !n.is_empty() && matches(rest, &n[1..]),
            Some((c, rest)) => n.first() == Some(c) && matches(rest, &n[1..]),
        }
    }
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    matches(&p, &n)
}

/// The private key files among the names of an ssh folder: a file with its
/// `.pub` beside it, or one named like a key (`id_…`). Names only — no file
/// is opened.
pub fn key_names(folder: &[String]) -> Vec<String> {
    let mut found: Vec<String> = folder
        .iter()
        .filter(|name| !name.ends_with(".pub"))
        .filter(|name| name.starts_with("id_") || folder.contains(&format!("{name}.pub")))
        .take(MAX_NAMES)
        .cloned()
        .collect();
    found.sort();
    found
}

/// The key files in the user's own ssh folder, written `~/.ssh/<name>`:
/// ssh expands the `~` itself (Windows too), so the note carries neither the
/// home folder nor the account name in it — with a hosted model, both would
/// leave the computer.
pub fn key_files() -> Vec<String> {
    let Some(dir) = crate::paths::home_dir().map(|home| home.join(".ssh")) else {
        return Vec::new();
    };
    let names: Vec<String> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    key_names(&names)
        .into_iter()
        .map(|name| format!("~/.ssh/{name}"))
        .collect()
}

/// The system note for a turn that may run commands: what the model needs
/// to open an ssh connection by itself, without the user spelling out the
/// command.
pub fn note(names: &[String], keys: &[String]) -> Option<String> {
    if names.is_empty() && keys.is_empty() {
        return None;
    }
    let mut text = String::from("SSH from this computer:");
    if !names.is_empty() {
        text.push_str(&format!(
            " The user has set up these hosts in their ssh config: {}. Reach one with \
             `ssh <name> <command>` — ssh picks the key itself. They are different machines, \
             and most have nothing to do with the task: use a host only when the user or the \
             project's own files name it, by this name or by its address. When the machine \
             you need does not answer, say so and ask — never try the other hosts to find it.",
            names.join(", ")
        ));
    }
    if !keys.is_empty() {
        text.push_str(&format!(
            " The user's key files: {}. For a host that is not set up, log in with \
             `ssh -i <key file> <host> <command>`, the key file written as given here; a key \
             named after the host is the likely one, otherwise try them in turn. Without a \
             user name ssh logs in as the user of this computer: leave it out unless the user \
             named one, and if that is refused, ask for the name — never go through common \
             names like admin, root or pi.",
            keys.join(", ")
        ));
    }
    text.push_str(
        " If the user names a machine and you know neither a set-up host for it nor its \
         address, ask for the address — do not guess host names.",
    );
    text.push_str(
        " A wrong key fails at once with \"Permission denied\" — then try the next or ask \
         the user. Never read a key file or any other file in the ssh folder, and do not ask \
         the user to load keys or to type the ssh command for you.",
    );
    Some(text)
}

/// The program's bare name. Both separators count on every system: a Windows
/// path is no path to `Path` on Linux.
fn program(argv: &[String]) -> String {
    let first = argv.first().map(String::as_str).unwrap_or_default();
    let name = first
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(first)
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Whether the line calls ssh or one of its companions.
pub fn is_ssh(argv: &[String]) -> bool {
    matches!(program(argv).as_str(), "ssh" | "scp" | "sftp")
}

/// An `ssh`, `scp` or `sftp` line as it runs here: nobody can answer a
/// password or passphrase prompt, so it must fail at once instead of waiting
/// for one forever. All three take the option the same way.
pub fn without_prompt(mut argv: Vec<String>) -> Vec<String> {
    let set = argv
        .iter()
        .any(|a| a.to_ascii_lowercase().contains("batchmode"));
    if is_ssh(&argv) && argv.len() > 1 && !set {
        argv.splice(1..1, ["-o".to_string(), "BatchMode=yes".to_string()]);
    }
    argv
}

/// What a blocked ssh line should have been.
pub const BLOCKED_HINT: &str = " For ssh: a key file may only stand right after `-i` of a plain \
     `ssh` call (`ssh -i <key file> <host> <command>`), nowhere else in the line, and the \
     files in ~/.ssh are not to be read. A host the user has set up needs no key file: \
     `ssh <host> <command>`.";

#[cfg(test)]
mod tests {
    use super::{included, is_ssh, key_names, names, note, without_prompt};

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn only_the_plain_host_names_of_a_config_are_read() {
        let config = "# comment\nHost box1 box2\n    HostName 10.0.0.5\n    User someone\n    \
                      IdentityFile ~/.ssh/id_box\n\nhost=build\nHost *\n    ServerAliveInterval 30\n\
                      Host *.example.com !bad box1\nMatch host other\nHostName stray\n";
        assert_eq!(names(config), ["box1", "box2", "build"]);
        assert!(names("").is_empty());
    }

    #[test]
    fn the_files_a_config_pulls_in_are_read_inside_the_ssh_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("config.d");
        std::fs::create_dir(&sub).unwrap();
        for name in ["b.conf", "a.conf", "notes.txt"] {
            std::fs::write(sub.join(name), "Host x\n").unwrap();
        }
        let config = "Include config.d/*.conf\ninclude ~/.ssh/extra more\n\
                      Include /etc/ssh/other ../up ~/elsewhere */deep\nHost box1\n";
        assert_eq!(
            included(config, dir.path()),
            [
                sub.join("a.conf"),
                sub.join("b.conf"),
                dir.path().join("extra"),
                dir.path().join("more"),
            ]
        );
        assert!(included("Host box1\n", dir.path()).is_empty());
    }

    #[test]
    fn the_note_names_hosts_and_key_files() {
        let hosts = words(&["box1", "build"]);
        let keys = words(&["~/.ssh/id_box"]);
        let text = note(&hosts, &keys).unwrap();
        assert!(
            text.contains("box1, build") && text.contains("~/.ssh/id_box"),
            "{text}"
        );
        assert!(note(&hosts, &[]).unwrap().contains("box1, build"));
        // The list is no invitation to try one host after the other.
        assert!(text.contains("never try the other hosts"), "{text}");
        assert!(
            !note(&[], &keys)
                .unwrap()
                .contains("never try the other hosts")
        );
        assert!(note(&[], &keys).unwrap().contains("ssh -i"));
        assert!(note(&[], &[]).is_none());
    }

    #[test]
    fn key_files_are_told_by_their_name() {
        let folder = words(&[
            "config",
            "known_hosts",
            "authorized_keys",
            "id_ed25519",
            "id_ed25519.pub",
            "id_box",
            "work",
            "work.pub",
            "notes.txt",
        ]);
        assert_eq!(key_names(&folder), ["id_box", "id_ed25519", "work"]);
        assert!(key_names(&[]).is_empty());
    }

    #[test]
    fn an_ssh_line_never_waits_for_a_prompt() {
        assert_eq!(
            without_prompt(words(&["ssh", "box1", "uptime"])),
            words(&["ssh", "-o", "BatchMode=yes", "box1", "uptime"])
        );
        assert_eq!(
            without_prompt(words(&["SSH.EXE", "box1"])),
            words(&["SSH.EXE", "-o", "BatchMode=yes", "box1"])
        );
        assert_eq!(
            without_prompt(words(&["scp", "a", "box1:b"])),
            words(&["scp", "-o", "BatchMode=yes", "a", "box1:b"])
        );
        assert_eq!(
            without_prompt(words(&["sftp", "box1"])),
            words(&["sftp", "-o", "BatchMode=yes", "box1"])
        );
        for line in [
            &["ssh", "-o", "BatchMode=no", "box1"][..],
            &["ssh", "-oBatchMode=yes", "box1"],
            &["ssh"],
            &["scp", "-o", "BatchMode=no", "a", "box1:b"],
            &["git", "push"],
        ] {
            assert_eq!(without_prompt(words(line)), words(line));
        }
        assert!(is_ssh(&words(&["scp", "a", "b"])));
        assert!(is_ssh(&words(&[
            "C:\\Windows\\System32\\OpenSSH\\ssh.exe",
            "x"
        ])));
        assert!(!is_ssh(&words(&["sshpass", "x"])));
    }
}
