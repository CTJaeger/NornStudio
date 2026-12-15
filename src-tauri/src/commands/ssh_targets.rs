//! What the model is told about ssh: the hosts the user has set up, by name
//! only. Without it a model guesses addresses, names key files (which the
//! command guard blocks) or asks the user to load keys by hand.

use std::path::Path;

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

/// The names in the user's own ssh config; none when there is no config.
pub fn configured() -> Vec<String> {
    crate::paths::home_dir()
        .and_then(|home| std::fs::read_to_string(home.join(".ssh").join("config")).ok())
        .map(|text| names(&text))
        .unwrap_or_default()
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

/// The key files in the user's own ssh folder, with their full path.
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
        .map(|name| dir.join(name).display().to_string())
        .collect()
}

/// This computer's user name in lower case — the likely name on the user's
/// other machines too. Only a plain name.
pub fn local_user() -> Option<String> {
    let name = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .ok()?
        .to_lowercase();
    let plain = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    plain.then_some(name)
}

/// The system note for a turn that may run commands: what the model needs
/// to open an ssh connection by itself, without the user spelling out the
/// command.
pub fn note(names: &[String], keys: &[String], user: Option<&str>) -> Option<String> {
    if names.is_empty() && keys.is_empty() {
        return None;
    }
    let mut text = String::from("SSH from this computer:");
    if !names.is_empty() {
        text.push_str(&format!(
            " The user has set up these hosts in their ssh config: {}. Reach one with \
             `ssh <name> <command>` — ssh picks the key itself.",
            names.join(", ")
        ));
    }
    if !keys.is_empty() {
        text.push_str(&format!(
            " The user's key files: {}. For a host that is not set up, log in with \
             `ssh -i <key file> <user>@<host> <command>`; a key named after the host is the \
             likely one, otherwise try them in turn.",
            keys.join(", ")
        ));
    }
    if let Some(user) = user.filter(|_| !keys.is_empty()) {
        text.push_str(&format!(
            " When no user name is known for a host, try `{user}` (the name on this computer) \
             once; if that is refused, ask the user for the name — never go through common \
             names like admin, root or pi."
        ));
    }
    text.push_str(
        " If the user names a machine and you know neither a set-up host for it nor its \
         address, ask for the address and the user name — do not guess host names.",
    );
    text.push_str(
        " A wrong key fails at once with \"Permission denied\" — then try the next or ask \
         the user. Never read a key file or any other file in the ssh folder, and do not ask \
         the user to load keys or to type the ssh command for you.",
    );
    Some(text)
}

fn program(argv: &[String]) -> String {
    let first = argv.first().map(String::as_str).unwrap_or_default();
    let name = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first)
        .to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// Whether the line calls ssh or one of its companions.
pub fn is_ssh(argv: &[String]) -> bool {
    matches!(program(argv).as_str(), "ssh" | "scp" | "sftp")
}

/// An `ssh` line as it runs here: nobody can answer a password or passphrase
/// prompt, so it must fail at once instead of waiting for one forever.
pub fn without_prompt(mut argv: Vec<String>) -> Vec<String> {
    let set = argv
        .iter()
        .any(|a| a.to_ascii_lowercase().contains("batchmode"));
    if program(&argv) == "ssh" && argv.len() > 1 && !set {
        argv.splice(1..1, ["-o".to_string(), "BatchMode=yes".to_string()]);
    }
    argv
}

/// What a blocked ssh line should have been.
pub const BLOCKED_HINT: &str = " For ssh: a key file may only stand right after `-i` of a plain \
     `ssh` call (`ssh -i <key file> <user>@<host> <command>`), nowhere else in the line, and the \
     files in ~/.ssh are not to be read. A host the user has set up needs no key file: \
     `ssh <host> <command>`.";

#[cfg(test)]
mod tests {
    use super::{is_ssh, key_names, names, note, without_prompt};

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
    fn the_note_names_hosts_and_key_files() {
        let hosts = words(&["box1", "build"]);
        let keys = words(&["/home/u/.ssh/id_box"]);
        let text = note(&hosts, &keys, Some("someone")).unwrap();
        assert!(text.contains("try `someone`"), "{text}");
        assert!(
            !note(&hosts, &[], Some("someone"))
                .unwrap()
                .contains("someone")
        );
        assert!(
            text.contains("box1, build") && text.contains("/home/u/.ssh/id_box"),
            "{text}"
        );
        assert!(note(&hosts, &[], None).unwrap().contains("box1, build"));
        assert!(note(&[], &keys, None).unwrap().contains("ssh -i"));
        assert!(note(&[], &[], None).is_none());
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
        for line in [
            &["ssh", "-o", "BatchMode=no", "box1"][..],
            &["ssh", "-oBatchMode=yes", "box1"],
            &["ssh"],
            &["scp", "a", "box1:b"],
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
