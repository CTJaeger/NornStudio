//! Confined commands: what a command of the model can write is held to the
//! project folder — or to nothing — by the operating system and not by the
//! approval cards.
//!
//! On Windows the command starts suspended, its integrity level is set to
//! Low, and only then does it run. Windows refuses a Low process every write
//! to what is not itself marked Low — the user's folders, the other projects,
//! the temp folder — and every program the command starts inherits the level.
//!
//! By itself that is read only, and nothing of the user's is changed for it.
//! Writing inside the project takes the user's word for that folder: the
//! folder is then marked Low (`command_confine_project_set`), which lasts
//! until it is taken back there, and lets every Low program write in it.
//!
//! Elsewhere there is no such mode yet, and a turn that asks for it gets an
//! error instead of an unconfined command.

/// Told to the model in place of the run where the mode does not exist.
#[cfg(not(windows))]
pub const UNAVAILABLE: &str =
    "confined commands are not available on this system; the command was not run";

/// Whether this build can confine a command.
#[tauri::command]
pub fn command_confine_available() -> bool {
    cfg!(windows)
}

#[cfg(windows)]
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
    fn SetTokenInformation(token: isize, class: u32, info: *const u8, length: u32) -> i32;
    fn ConvertStringSidToSidW(text: *const u16, sid: *mut *mut u8) -> i32;
    fn GetLengthSid(sid: *const u8) -> u32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CloseHandle(handle: isize) -> i32;
    fn LocalFree(memory: *mut u8) -> *mut u8;
}

#[cfg(windows)]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtResumeProcess(process: isize) -> i32;
}

/// TOKEN_MANDATORY_LABEL: one SID with its attributes.
#[cfg(windows)]
#[repr(C)]
struct MandatoryLabel {
    sid: *mut u8,
    attributes: u32,
}

/// CREATE_SUSPENDED: the command must not run a single instruction before
/// its level is set.
#[cfg(windows)]
pub const CREATE_SUSPENDED: u32 = 0x0000_0004;

/// Sets the suspended process to the Low integrity level and lets it run.
/// On an error the process is still suspended and has to be ended by the
/// caller: it must never run unconfined.
#[cfg(windows)]
pub fn lower_and_resume(process: isize) -> Result<(), String> {
    const TOKEN_QUERY: u32 = 0x0008;
    const TOKEN_ADJUST_DEFAULT: u32 = 0x0080;
    const TOKEN_INTEGRITY_LEVEL: u32 = 25;
    const SE_GROUP_INTEGRITY: u32 = 0x20;
    // The Low mandatory level.
    let low: Vec<u16> = "S-1-16-4096\0".encode_utf16().collect();

    let mut token = 0isize;
    // SAFETY: the handle is the caller's open process; the result is checked.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY | TOKEN_ADJUST_DEFAULT, &mut token) } == 0 {
        return Err(format!(
            "cannot open the command's token: {}",
            std::io::Error::last_os_error()
        ));
    }
    let mut sid = std::ptr::null_mut();
    // SAFETY: a NUL-ended constant; the SID is freed below.
    if unsafe { ConvertStringSidToSidW(low.as_ptr(), &mut sid) } == 0 {
        let error = std::io::Error::last_os_error();
        // SAFETY: open and ours.
        unsafe { CloseHandle(token) };
        return Err(format!("cannot name the low level: {error}"));
    }
    let label = MandatoryLabel {
        sid,
        attributes: SE_GROUP_INTEGRITY,
    };
    // SAFETY: the struct matches TOKEN_MANDATORY_LABEL, the SID is valid
    // until it is freed right after the call.
    let set = unsafe {
        SetTokenInformation(
            token,
            TOKEN_INTEGRITY_LEVEL,
            std::ptr::addr_of!(label) as *const u8,
            std::mem::size_of::<MandatoryLabel>() as u32 + GetLengthSid(sid),
        )
    };
    let error = std::io::Error::last_os_error();
    // SAFETY: both are ours and used no more.
    unsafe {
        LocalFree(sid);
        CloseHandle(token);
    }
    if set == 0 {
        return Err(format!("cannot lower the command's level: {error}"));
    }
    // SAFETY: the caller's open process handle.
    let status = unsafe { NtResumeProcess(process) };
    if status < 0 {
        return Err(format!("cannot start the confined command: {status:#x}"));
    }
    Ok(())
}

/// Where a confined command keeps its temporary files: the folder Windows
/// itself marks Low. Without it the command has no temp folder it can use.
#[cfg(windows)]
pub fn low_temp() -> Option<std::path::PathBuf> {
    let dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("Temp")
        .join("Low");
    dir.is_dir().then_some(dir)
}

/// Whether confined commands can write in this folder.
#[tauri::command]
pub async fn command_confine_project(root: String) -> Result<bool, String> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || project::writable(std::path::Path::new(&root)))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        Ok(false)
    }
}

/// Lets confined commands write in this folder, or takes that back. Called
/// on the user's click only; answers what holds afterwards.
#[tauri::command]
pub async fn command_confine_project_set(root: String, on: bool) -> Result<bool, String> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || project::set(std::path::Path::new(&root), on))
            .await
            .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = (root, on);
        Err(UNAVAILABLE.to_string())
    }
}

/// Whether confined commands can write in this folder; never an error, a
/// folder that cannot be asked counts as closed.
pub fn project_writable(root: &std::path::Path) -> bool {
    #[cfg(windows)]
    {
        project::writable(root).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = root;
        false
    }
}

/// The mark on a project folder that lets Low programs write in it.
#[cfg(windows)]
mod project {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};

    use super::{CloseHandle, LocalFree, OpenProcessToken};

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn GetNamedSecurityInfoW(
            name: *const u16,
            kind: u32,
            info: u32,
            owner: *mut *mut u8,
            group: *mut *mut u8,
            dacl: *mut *mut u8,
            sacl: *mut *mut u8,
            descriptor: *mut *mut u8,
        ) -> u32;
        fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor: *const u8,
            revision: u32,
            info: u32,
            text: *mut *mut u16,
            length: *mut u32,
        ) -> i32;
        fn GetTokenInformation(
            token: isize,
            class: u32,
            info: *mut u8,
            length: u32,
            needed: *mut u32,
        ) -> i32;
        fn ConvertSidToStringSidW(sid: *const u8, text: *mut *mut u16) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
    }

    const DACL: u32 = 0x4;
    const LABEL: u32 = 0x10;

    /// Reads a NUL-ended wide string and frees it.
    ///
    /// # Safety
    /// `text` is a LocalAlloc'd, NUL-ended wide string that nobody else uses.
    unsafe fn take_wide(text: *mut u16) -> String {
        let mut len = 0;
        // SAFETY: NUL-ended by contract.
        while unsafe { *text.add(len) } != 0 {
            len += 1;
        }
        // SAFETY: `len` units were just walked.
        let out = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
        // SAFETY: ours by contract.
        unsafe { LocalFree(text as *mut u8) };
        out
    }

    /// One part of the folder's security descriptor in its text form, which
    /// reads the same in every language.
    fn sddl(path: &Path, info: u32) -> Result<String, String> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut descriptor = std::ptr::null_mut();
        let null = std::ptr::null_mut;
        // SAFETY: a NUL-ended path; only the descriptor is asked for and it
        // is freed below. 1 = SE_FILE_OBJECT.
        let code = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                1,
                info,
                null(),
                null(),
                null(),
                null(),
                &mut descriptor,
            )
        };
        if code != 0 {
            return Err(format!(
                "cannot read the folder's rights: {}",
                std::io::Error::from_raw_os_error(code as i32)
            ));
        }
        let mut text = std::ptr::null_mut();
        // SAFETY: the descriptor is valid until freed; 1 = SDDL_REVISION_1.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                descriptor,
                1,
                info,
                &mut text,
                std::ptr::null_mut(),
            )
        };
        let error = std::io::Error::last_os_error();
        // SAFETY: ours and used no more.
        unsafe { LocalFree(descriptor) };
        if ok == 0 {
            return Err(format!("cannot read the folder's rights: {error}"));
        }
        // SAFETY: a fresh NUL-ended string from the call above.
        Ok(unsafe { take_wide(text) })
    }

    /// The entries of one SDDL list as (flags, account).
    fn entries(sddl: &str) -> impl Iterator<Item = (&str, &str)> {
        sddl.split('(').skip(1).filter_map(|entry| {
            let entry = entry.split(')').next()?;
            let mut fields = entry.split(';');
            let flags = fields.nth(1)?;
            Some((flags, fields.nth(3)?))
        })
    }

    /// Whether the label in this SDDL text is the Low one.
    pub(super) fn is_low(label: &str) -> bool {
        entries(label).any(|(_, level)| level == "LW" || level == "S-1-16-4096")
    }

    /// Whether the list gives this account rights of its own on the folder —
    /// not ones that come down from above.
    pub(super) fn has_own_entry(dacl: &str, sid: &str) -> bool {
        entries(dacl).any(|(flags, account)| account == sid && !flags.contains("ID"))
    }

    pub fn writable(root: &Path) -> Result<bool, String> {
        Ok(is_low(&sddl(&checked(root)?, LABEL)?))
    }

    /// The SID of the user the app runs as.
    fn own_sid() -> Result<String, String> {
        let mut token = 0isize;
        // SAFETY: the pseudo handle of this process; 0x8 = TOKEN_QUERY.
        if unsafe { OpenProcessToken(GetCurrentProcess(), 0x8, &mut token) } == 0 {
            return Err(format!(
                "cannot tell who runs the app: {}",
                std::io::Error::last_os_error()
            ));
        }
        // TOKEN_USER: a pointer to the SID, its attributes, then the SID.
        let mut buffer = [0u64; 16];
        let mut needed = 0u32;
        // SAFETY: the buffer is aligned for the pointer at its start and its
        // size is passed; 1 = TokenUser.
        let got = unsafe {
            GetTokenInformation(
                token,
                1,
                buffer.as_mut_ptr() as *mut u8,
                std::mem::size_of_val(&buffer) as u32,
                &mut needed,
            )
        };
        let error = std::io::Error::last_os_error();
        // SAFETY: open and ours.
        unsafe { CloseHandle(token) };
        if got == 0 {
            return Err(format!("cannot tell who runs the app: {error}"));
        }
        let sid = buffer[0] as usize as *const u8;
        let mut text = std::ptr::null_mut();
        // SAFETY: the SID lies in `buffer`, which is alive.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return Err(format!(
                "cannot tell who runs the app: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: a fresh NUL-ended string from the call above.
        Ok(unsafe { take_wide(text) })
    }

    /// The folder as Windows names it, or why it is none to mark: the mark
    /// opens a folder to every Low program, so it goes on a project folder
    /// and on nothing wider.
    pub(super) fn checked(root: &Path) -> Result<PathBuf, String> {
        let full = std::fs::canonicalize(root).map_err(|e| format!("{}: {e}", root.display()))?;
        if !full.is_dir() {
            return Err(format!("{} is not a folder", root.display()));
        }
        let text = full.to_string_lossy();
        // canonicalize answers `\\?\C:\…`; a share answers `\\?\UNC\…`.
        let plain = text.strip_prefix(r"\\?\").unwrap_or(&text);
        if plain.starts_with("UNC\\") || plain.starts_with(r"\\") {
            return Err("a folder on a network share is not marked".to_string());
        }
        let plain = PathBuf::from(plain);
        if plain.parent().is_none() {
            return Err("a whole drive is not marked".to_string());
        }
        let within = |outer: &Path, inner: &Path| {
            let (outer, inner) = (
                outer.to_string_lossy().to_lowercase(),
                inner.to_string_lossy().to_lowercase(),
            );
            inner == outer || inner.starts_with(&format!("{}\\", outer.trim_end_matches('\\')))
        };
        if crate::paths::home_dir().is_some_and(|home| within(&plain, &home)) {
            return Err("the user folder and what holds it are not marked".to_string());
        }
        for key in [
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ] {
            let system = std::env::var_os(key).map(PathBuf::from);
            if system.is_some_and(|dir| within(&dir, &plain) || within(&plain, &dir)) {
                return Err("a system folder is not marked".to_string());
            }
        }
        Ok(plain)
    }

    /// Runs the system's own rights tool on the folder.
    fn icacls(root: &Path, args: &[&str]) -> Result<(), String> {
        let tool = PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot is not set")?)
            .join("System32")
            .join("icacls.exe");
        // 0x0800_0000 = CREATE_NO_WINDOW.
        let status = std::process::Command::new(tool)
            .arg(root)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000)
            .status()
            .map_err(|e| format!("cannot run icacls: {e}"))?;
        status
            .success()
            .then_some(())
            .ok_or_else(|| "Windows refused the change".to_string())
    }

    pub fn set(root: &Path, on: bool) -> Result<bool, String> {
        let root = checked(root)?;
        // The level goes to the folder and, inherited, to all it holds.
        let level = if on { "(OI)(CI)L" } else { "(OI)(CI)M" };
        let holds = |root: &Path| sddl(root, LABEL).map(|label| is_low(&label) == on);
        if icacls(&root, &["/setintegritylevel", level]).is_ok() && holds(&root)? {
            return Ok(on);
        }
        // Setting the level takes a right the owner of a folder does not
        // have by default. It is given for the one change and taken away
        // again — unless the account already has an entry of its own there,
        // which taking away would remove with it.
        let sid = own_sid()?;
        if has_own_entry(&sddl(&root, DACL)?, &sid) {
            return Err(
                "Windows refused the change, and the folder has rights of its own for this \
                 account that must stay as they are; nothing was changed"
                    .to_string(),
            );
        }
        let account = format!("*{sid}");
        icacls(&root, &["/grant", &format!("{account}:(OI)(CI)(WO)")])
            .map_err(|e| format!("{e}; nothing was changed"))?;
        let set = icacls(&root, &["/setintegritylevel", level]);
        let taken = icacls(&root, &["/remove:g", &account]);
        set?;
        taken.map_err(|e| format!("{e}: the right given for the change is still on the folder"))?;
        if !holds(&root)? {
            return Err("the folder did not take the change".to_string());
        }
        Ok(on)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;

    fn confined(dir: &std::path::Path, line: &str) -> std::process::Output {
        let child = std::process::Command::new("cmd")
            .args(["/d", "/s", "/c"])
            .raw_arg(format!("\"{line}\""))
            .current_dir(dir)
            .creation_flags(0x0800_0000 | CREATE_SUSPENDED)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        lower_and_resume(child.as_raw_handle() as isize).unwrap();
        child.wait_with_output().unwrap()
    }

    #[test]
    fn the_label_is_read_from_the_text_form() {
        assert!(project::is_low("S:(ML;OICI;NW;;;LW)"));
        assert!(project::is_low("S:AI(ML;OICIID;NW;;;LW)"));
        assert!(!project::is_low("S:(ML;OICI;NW;;;ME)"));
        assert!(!project::is_low(""));
        let dacl = "D:AI(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICIID;FA;;;BA)";
        assert!(project::has_own_entry(dacl, "S-1-5-21-1-2-3-1001"));
        assert!(!project::has_own_entry(
            "D:AI(A;OICIID;FA;;;S-1-5-21-1-2-3-1001)",
            "S-1-5-21-1-2-3-1001"
        ));
        assert!(!project::has_own_entry(dacl, "S-1-5-21-1-2-3-1002"));
    }

    #[test]
    fn what_is_no_project_folder_is_not_marked() {
        let home = crate::paths::home_dir().unwrap();
        assert!(project::checked(&home).is_err());
        assert!(project::checked(home.parent().unwrap()).is_err());
        let windows = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert!(project::checked(&windows).is_err());
        assert!(project::checked(&windows.join("System32")).is_err());
        let drive = windows.ancestors().last().unwrap().to_path_buf();
        assert!(project::checked(&drive).is_err());
        assert!(project::checked(&windows.join("no-such-folder")).is_err());
        // A folder of one's own is one.
        let own = project_dir();
        assert!(project::checked(own.path()).is_ok());
    }

    /// Beside the test binary, not in the temp folder: there the rights are
    /// those of an ordinary project folder.
    fn project_dir() -> tempfile::TempDir {
        let here = std::env::current_exe().unwrap();
        tempfile::tempdir_in(here.parent().unwrap()).unwrap()
    }

    #[test]
    fn a_marked_project_takes_writes_and_what_lies_beside_it_does_not() {
        let base = project_dir();
        let (inside, beside) = (base.path().join("project"), base.path().join("beside"));
        std::fs::create_dir_all(inside.join("sub")).unwrap();
        std::fs::create_dir(&beside).unwrap();
        std::fs::write(inside.join("old.txt"), "old").unwrap();
        let writes = |dir: &std::path::Path, line: &str| confined(dir, line).status.success();

        assert!(!project::writable(&inside).unwrap());
        assert!(!writes(&inside, "echo x> new.txt"));

        assert!(project::set(&inside, true).unwrap());
        assert!(project::writable(&inside).unwrap());
        assert!(writes(&inside, "echo x> new.txt"));
        assert!(writes(&inside, "echo x>> old.txt"));
        assert!(writes(&inside, "echo x> sub\\deep.txt"));
        assert!(writes(&inside, "mkdir made && echo x> made\\a.txt"));
        assert!(writes(&inside, "del new.txt"));
        // Out of the project: by a path, and from a folder beside it.
        assert!(!writes(&inside, "echo x> ..\\beside\\out.txt"));
        assert!(!writes(&beside, "echo x> out.txt"));
        assert!(!beside.join("out.txt").exists());
        assert!(!project::writable(&beside).unwrap());

        assert!(!project::set(&inside, false).unwrap());
        assert!(!project::writable(&inside).unwrap());
        assert!(!writes(&inside, "echo x> again.txt"));
        assert!(!writes(&inside, "echo x>> old.txt"));
        assert!(!writes(&inside, "echo x> made\\b.txt"));
    }

    #[test]
    fn a_confined_command_reads_and_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("there.txt"), "content").unwrap();

        let read = confined(dir.path(), "type there.txt");
        assert!(read.status.success());
        assert_eq!(String::from_utf8_lossy(&read.stdout).trim(), "content");

        assert!(!confined(dir.path(), "echo x> new.txt").status.success());
        assert!(!dir.path().join("new.txt").exists());
        // Not an existing file, not through a program it starts, not by
        // deleting.
        confined(dir.path(), "echo more>> there.txt");
        confined(dir.path(), "cmd /c echo x^> child.txt");
        confined(dir.path(), "del there.txt");
        confined(dir.path(), "mkdir sub");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("there.txt")).unwrap(),
            "content"
        );
        assert!(!dir.path().join("child.txt").exists());
        assert!(!dir.path().join("sub").exists());
    }

    #[test]
    fn the_level_of_a_confined_command_is_low() {
        let dir = tempfile::tempdir().unwrap();
        let out = confined(
            dir.path(),
            r"%SystemRoot%\System32\whoami.exe /groups /fo csv",
        );
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("S-1-16-4096"), "{text}");
    }
}
