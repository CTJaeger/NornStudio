# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- The model picker knows which servers answer: every provider is asked, not
  only the chosen one, and a model of a server that does not answer is greyed
  out and cannot be picked. The answer also keeps each list current — a model
  loaded since shows, one taken away goes.

## [0.49.0] - 2027-01-01

### Added

- The app updates itself. Settings → About offers a newer release with an
  Install button: it asks before starting, shows the download progress and
  can be cancelled. The download is checked against a signature made for
  that exact version and file, so only the release the project published
  can ever be installed. In place is possible for the AppImage and the
  Windows installers; every other package (deb, rpm, pacman, macOS) gets
  the notice and a link to the release page. Install waits while an answer
  is running or an editor tab has unsaved changes. Releases up to 0.49.0
  still install by hand — the in-app path starts with the next one.

## [0.48.0] - 2027-01-01

### Added

- The preview keeps several pages as tabs: a page opened from the address
  bar or by the model gets a tab of its own, a link followed inside a page
  stays in its tab. Each chat has its own tabs; they stay over a restart.

### Changed

- The status bar says less: one activity at a time (the others on hover),
  the count of running turns only from two on, no version number (it is
  under Settings → About). A failure reads in plain words where the cause
  is known, with the message on hover, and leaves after 20 seconds.

- The row of a generated picture names the model that drew it.

### Fixed

- `generate_image` without a named model no longer starts with a
  checkpoint that draws nothing (segmentation, sound): it takes the model
  that drew last on that server, and passes over one that failed and never
  drew.

## [0.47.0] - 2027-01-01

### Added

- A file of the project that an answer names in code style is a link: a
  click opens a page in the preview, a picture in the viewer and anything
  else in the editor. A picture an answer names inside the project, or
  that its turn wrote, shows under the answer; a page shows as a small
  picture of itself (its own HTML in a frame that runs and loads nothing).

### Changed

- A model server that cannot be reached is tried again for about two
  minutes before the turn ends: a restart of the server or a short network
  drop no longer costs the turn its work.

- A project without `AGENTS.md` and `NORN.md` gets its rules from
  `CLAUDE.md`, where it has one.

## [0.46.0] - 2027-01-01

### Added

- A question of the model with two or three answers shows them as buttons
  under it; a click sends the answer. A choice named only by its letter
  carries the name the answer gave it. One answer alone stays the draft in
  the input, as before.

### Changed

- A tool call with a slip in its shape is put right instead of sent back:
  arguments packed into a string, a number or a switch written as text,
  `null` for a field left out, and tool or field names carried over from
  other programs (`bash`, `file_path`, `old_string`, a command as one line).

- Editing a file finds its place more often: characters that only look
  alike (curly and straight quotes, dashes, non-breaking blanks) and blanks
  at the ends of lines no longer hide it. A miss names the closest passage
  with its line numbers, and a path that does not exist names the files it
  probably means or the first folder that is missing.

## [0.45.0] - 2027-01-01

### Added

- "Send now" on a message that waits behind a running answer: stops the
  answer and sends the message at once, without a "cancelled" line in the
  chat. The model is told where the stopped answer stood (its step list and
  what it had run), so it goes on from there instead of starting over. The
  hint of a waiting message now says what happens to it: it is handed over
  at the next step.

- Confined command mode (Windows, per chat, beside manual and auto):
  commands run without a card — only the hard safety floor stops one — and
  the operating system keeps every command from creating or changing a file
  outside the project. Whether
  commands may write inside the project folder is a switch of its own under
  the mode: it marks the folder, asks first and can be taken back. Without
  it commands only read, and files change through the file tools.

## [0.44.0] - 2027-01-01

### Added

- A chat can be saved as a Markdown file ("⋯" menu of the chat): the
  messages in order, each tool call as one line.

- An earlier message of yours can be edited and sent again ("Edit" beside
  it): the chat continues from there, what came after it is dropped.

- Command palette (Ctrl+K or Ctrl+Shift+P): finds a view, a chat or a recent
  project by name and opens it. Ctrl+N starts a new chat, Ctrl+, opens the
  settings.

## [0.43.0] - 2027-01-01

### Added

- Backup (Settings → General): writes the chats with their checkpoints, the
  memory notes, the global rules, the skill sources and the settings into
  one file. Adding from a backup only adds what is missing; keys and what
  was allowed (folders, commands, machines) are never part of one.

- Plan mode (per chat, in the rights menu): the model only reads, searches
  and asks, and answers with a plan. "Carry out the plan" leaves the mode
  and starts the work.

- New version notice: Settings → About asks the release feed on a click and,
  unless switched off there, once a day at start. Nothing is downloaded or
  installed — a newer version shows with a link to its release page.

### Changed

- Dependency bumps: `quick-xml` 0.43.0, `tokio` 1.55.1, `dompurify` 3.5.2.

### Security

- `zbus` 5.19.2 → 5.19.3 and 6.11.1 → 6.12.0 (lock file only): clears the
  advisory RUSTSEC-2026-0752 that `cargo audit` reports.

## [0.42.2] - 2026-12-31

### Security

- `git2` 0.21 → 0.22 (with `libgit2-sys` 0.19.0): clears the unsound
  advisory RUSTSEC-2026-0706 (potential undefined behavior in
  `DiffBinaryFile::data()`, a method the app never calls). The 0.22 API
  changes are covered: `Branch::name()` and the string-array iterators
  now fail on a non-UTF-8 name instead of returning `None`, and the
  checkout/diff path setters return errors instead of panicking — the
  app skips or reports those, as before.

## [0.42.1] - 2026-12-31

### Security

- `keyring` 3 → 4: the `v1` feature keeps the Entry API, and the tree drops
  the secret-service 4 / zbus 4 chain (no fixed release for the open
  advisories) for secret-service 5.2.0 on the fixed zbus 5.19.2. The scoped
  audit ignores that covered those findings are removed with the chain.
- `libc` 0.2.192 and `notify` 9.0.1.

### Changed

- Dependency bumps: `@sveltejs/kit` 3.7.0, `marked` 18.4.4,
  `@sveltejs/vite-plugin-svelte` 7.4.0.

## [0.42.0] - 2026-12-31

### Added

- Step list in the chat: for a task of several steps the model can name the
  steps once and mark them as it goes (`update_plan`). The list stands under
  the running turn and stays with the finished answer.

### Changed

- `python -m py_compile` on files of the project counts as work inside the
  project, like running one of its scripts.
- Python started by a command writes its output as UTF-8, so umlauts and
  other signs in its messages arrive as they are.
- The model is told to use a host of the ssh config only when the user or
  the project names it, and to ask instead of trying the others.

### Security

- Updated `zbus` (5.19.2, 6.11.1), `zvariant` (5.15.2) and `libgit2-sys`
  (0.18.9) against recent advisories. The three findings that sit behind
  `keyring` 3 are ignored in `src-tauri/.cargo/audit.toml` until the
  keyring 3 → 4 upgrade lands.

## [0.41.1] - 2026-12-26

### Changed

- A command that fetches from an address outside the own network (`curl`,
  `wget`, `Invoke-WebRequest` and the like) asks in every command mode, each
  time. Requests to computers of the own network are as before.
- A program file a conversation made itself (`.exe`, `.bat`, `.cmd`, `.ps1`,
  `.msi`, …: written by a file tool or brought by a command) asks before its
  first start, in every command mode. Once let run, it is a program like any
  other.

## [0.41.0] - 2026-12-24

### Added

- A generated picture can go into the project: `save_generated` copies what
  `generate_image` or a ComfyUI workflow made to a path in the project, asking
  like any write. Commands cannot reach the folder those files lie in.

### Changed

- A ComfyUI server is checked for its runnable workflows by itself: when the
  Tools page first shows it and before the first turn that could use it.
  "Check workflows" is for checking again.

### Fixed

- Switching a chat to "Auto" for commands or to auto-approve holds at once:
  the turn that runs goes by it and its open card is answered, instead of
  asking on until the next turn.
- Picture previews in the chat keep their frame: the picture no longer hangs
  out of its box over the line below.

## [0.40.0] - 2026-12-23

### Added

- MCP servers say why they did not start: the settings show the server's
  own last error lines next to the reason, and each server has a restart
  button, also for picking up changed keys.
- Stage all and discard in source control: one button stages every
  change; a file's unstaged changes can be discarded after a question
  (an untracked file goes to the system trash).
- Regenerate the last answer: a button under the last answer drops it and
  sends the message before it again. What the dropped turn changed in
  files stays as it is.
- A checkpoint can take the files back too: "With files" rewinds the
  conversation and puts every file the later turns wrote back to its
  state from before; files they created are removed. The versions this
  replaces are kept and can be fetched from the explorer.
- Abort merge: a pull that ended in conflicts can be taken back from the
  source control pane; the files read as before the pull, other
  uncommitted changes stay.
- ComfyUI's own workflows as tools: the Tools page checks which of
  ComfyUI's official templates run on a connected server as they are
  (open-source, every model file present) and lists them, each one
  switched on or off. The model can run the ones left on: video from text
  or an image, segmentation, depth, 3D and more, with the fields each
  template exposes and image, video or audio files from the project. The
  results land next to generated images. Templates that do not run are
  listed with the reason, such as the model file that is missing.

### Changed

- Files keep their line endings, byte order mark and encoding when the
  assistant rewrites them; the editor opens and saves Windows-1252 and
  UTF-16 files.
- Fewer project files are mistaken for working files; no `.gitignore` is
  created in folders without a repository.
- Fewer failed edits: the assistant is shown the exact lines when its
  text differs only in whitespace.
- Long tasks with many steps no longer slow the app down with ever larger
  status updates.
- Plain explanations are no longer discarded and generated a second time
  because they contain words like "created" or "gefunden".
- PowerShell code blocks can be run on Linux/macOS; comment lines in cmd
  blocks are skipped.
- scp/sftp no longer wait for a password prompt; hosts from included ssh
  config files are known; the explorer sorts numbered files in order.
- Anthropic: long turns reuse the already sent part of the conversation,
  which lowers cost and waiting time.
- Gemini: tools of MCP servers with richer schemas no longer make the
  request fail.
- With the password vault, turns start without the second-long key
  lookup.
- Subscription connect: a second click no longer starts a second sign-in.
- Further pages of a long commit history load faster.
- A secret too long for the system credential store now says so.
- web_fetch can continue long pages with an offset and reads the first 2
  MB of larger ones.
- web_fetch keeps relative links so the model can follow a documentation.
- The search tool takes a file filter and context lines and returns
  results in a stable order.
- generate_image reports why a render failed and the actual size of the
  image.
- A search service that is out of quota or down is skipped for a few
  minutes instead of delaying every search.
- Push works for a new branch when the repository has exactly one remote.
  Not done: "Publish" button and "new branch" — new UI.
- Builds and package installs no longer flood the app with file events.
  Deliberately narrower than proposed: `target`, `dist`, `.svelte-kit`
  stay (the tree shows them), and metadata changes stay (a mode change is
  a git change).
- Clone, pull and push say plainly when there is no token for the server.
- Pull request and issue lists keep working after a repository was
  renamed.
- The repository picker lists up to 300 repositories.
- The preview shows the page title right after loading and no longer
  reports a missing favicon. Not done: accepting `confirm`/`prompt` —
  changes the tool's interface, a design decision.
- With the debug log on, Windows writes it to the app's local data
  folder. Not done: file log always on, menu item, deleting old files —
  the code records "rotated files are kept, never deleted" as the owner's
  decision (2026-12-10); needs a decision.
- Pasted images with a transparent background keep their dark content
  readable.
- A new repository shows its branch name before the first commit. Not
  done: the hint for a cut-off status list — UI text.
- Skills: multi-line descriptions and tag lists in the frontmatter are
  understood.
- Skills: names with umlauts get a readable /name (Prüfung → /pruefung).
- Audit: toolchains in a direct sub-folder (e.g. the Rust side of a Tauri
  project) are detected and offered as stages.
- Editor: an open, unedited tab shows the new content when its file is
  changed outside the editor.
- Editor: a file opened under two spellings of its path no longer gets
  two tabs.
- A full browser storage no longer interrupts opening a project.
- File tree and git status keep updating during long builds.
- The interface no longer flashes in English before switching to German.
- Source control: the diff is up to date after staging, unstaging and
  committing.
- Unsent text and attachments stay with their chat when you switch tabs.
- Long answers stream more smoothly and long chats open faster.
- The notice about attachments that are no longer stored appears once
  instead of with every message.
- No more superfluous automatic checkpoints when a compaction turns out
  to be unnecessary.
- Relinking a moved project keeps its chats.
- Open editor tabs without unsaved edits follow changes on disk.
- Source control: Ctrl+Enter commits.
- Rules page: "Edit" opens the provider's form directly; Escape works at
  once in the provider dialog.
- Agents: groups carry the chat title; the file target suggests the open
  file.
- Explorer: new files and folders can be created inside a folder via its
  menu.
- GitHub: clones go to the work folder when one is set; a running clone
  shows in the status bar.
- Pull requests can be commented; dates are readable.
- Settings search jumps to the row.
- Terminal: command history with the arrow keys; Enter jumps between
  search hits.
- Project search: Enter searches again.
- MCP: removing a server asks first.
- Project rail: the access state is current after a turn.
- Tools: "scanned x minutes ago" stays current.
- A busy model service is asked again: a rate limit or an overloaded
  service (429, 502, 503, 504, 529) no longer ends the turn, the request
  is repeated after a short pause, for every provider.
- A command that takes longer is no longer ended: a clone, a test run or
  a download that outlasts the wait runs on in the terminal; the model
  reads its output there and can stop it, as with a dev server.
- Every conversation is kept, and saving stays fast: the history is
  stored as one file per conversation, so a save writes only what
  changed instead of the whole history. Conversations are no longer
  dropped once there are more than 50; the existing history is taken
  over at the first start.
- New files no longer ask: a file the model creates in the project is
  written without a card; overwriting a file still asks. Files that run
  or configure code (scripts, build and tool configs, dotfiles, `.git`,
  `.vscode`) ask as before, new or not.
- A request to a computer of the own network may be allowed once — also
  when the model wraps it in `cmd /c` or saves the answer in the
  project's `.norn` folder; before, such a request asked every time.
- Any file can be attached to a chat: text and code of any extension
  reach the model as text, Excel and OpenDocument spreadsheets as one
  table per sheet, Word, PowerPoint and OpenDocument documents as their
  text, PDFs as before on Claude and Gemini. Any other file is announced
  with its name and size, and the model can save it into the project to
  work on it with commands. Up to 8 MB per file.

### Fixed

- Windows: programs left running in the terminal now end with the app,
  also after a crash; programs a finished command started keep running.
- Linux/macOS: stopping a turn now also ends the programs its command had
  started.
- Reading a very large or binary file no longer stalls the app; the
  assistant is told to search it instead.
- Files in Windows-1252 or UTF-16 (older VB/C# sources, .ini, .bat) are
  read correctly and keep their encoding when the assistant changes them.
- A file the assistant names by its full path is treated like the same
  file named from the project folder (folder grant applies).
- Linux/macOS: files the assistant creates are no longer readable by the
  owner only; restored files keep their permissions.
- The assistant is told when a folder listing is incomplete.
- Saving a file no longer waits for an unrelated slow file operation.
- Renaming `readme.md` to `README.md` in the explorer works.
- No more stray `[32m` fragments in the terminal output of coloured
  builds.
- A command that cannot be started now shows why in the terminal.
- Closing a running command in the terminal removes it for good.
- "Deleted files" only lists files a command of the assistant deleted.
- Grants and rewind points given at the same moment are no longer lost.
- The command check reads `cmd` lines the way cmd does.
- The command check looks behind more introducing words.
- The key folders are protected more reliably.
- A repository's history is protected against deletes by wildcard.
- Project commands are checked more strictly for paths outside the
  project.
- A review whose material is too large for the model now says so instead
  of ending as a clean result; large changes are cut to fit the model's
  context window.
- Reviews no longer stall on a question or approval card that nobody can
  see.
- After you deny a command or file change, the model is no longer pushed
  to keep going and no longer repeats its closing answer.
- An unanswered approval card or question no longer blocks other chats on
  the same provider.
- An MCP server that does not start no longer slows down every step of a
  turn.
- The model remembers what it wrote before a tool call and no longer
  repeats its plan or answer in the next step.
- New images, archives and other binary files no longer use up a review's
  budget; they are listed as skipped.
- Reading a growing log or file repeatedly is no longer mistaken for a
  stuck task.
- A stopped task no longer shows a step as still running, and the journal
  records a call that was stopped while it waited for approval.
- Settings files you removed no longer come back from the old settings
  folder at the next start.
- Single-file reviews are limited to files of the open folder.
- Gemini: a round with several tool calls is now answered in the form the
  API expects.
- Gemini: a stopped turn no longer leaves an empty entry in the next
  request.
- Gemini: tool calls of newer models keep their signature across rounds.
- Gemini and OpenAI-compatible servers: an error or a withheld answer in
  the stream now shows its reason instead of an empty answer.
- A slow local model that is still writing is no longer cut off after ten
  minutes.
- Stored keys are no longer reported missing when several lookups run at
  the same moment.
- OpenAI-compatible servers that send whole tool calls under one index,
  or without an id, now work.
- Non-Gemini models served through the Gemini API no longer get the
  Gemini context size assumed.
- The end of the model's reasoning now appears before the answer, not
  after it.
- A memory note may say where a key lives.
- Removing a provider no longer asks to unlock an old vault when the
  system keyring is in use.
- Connecting a Claude subscription now starts the CLI correctly on macOS.
- Memory notes refuse more kinds of keys and passwords.
- Subscription connect: error messages are trimmed more strictly.
- Gemini: model names are validated before use.
- web_fetch returns plain text, JSON, Markdown and source files unchanged
  instead of folding them into one line.
- web_fetch no longer refuses ordinary pages with many inline icons or
  unclosed list items as "too complex".
- The search tool finds matches in very long lines and goes on to the
  files after them.
- An MCP server that crashed or ended its session is started again on
  next use.
- An MCP server that fails to start no longer slows down every chat
  round.
- MCP calls over HTTP return as soon as the answer arrives, also when the
  server keeps the stream open.
- Stopping a chat also tells a local MCP server to stop working on the
  call.
- generate_image no longer leaves abandoned jobs in the ComfyUI queue and
  waits its turn behind running jobs.
- generate_image picks a supported model by itself when none is named.
- Z-Image fails with a clear message instead of rendering with a foreign
  VAE.
- The project search reads UTF-16 files and finds umlauts in older
  Windows-encoded files.
- web_fetch shows umlauts of older Latin-1 / Windows-1252 pages
  correctly.
- web_fetch reads pages wrapped in a form and keeps an article's headline
  and byline.
- One malformed output line no longer cuts off a running MCP server.
- An MCP server switched off while it was starting no longer stays alive.
- A damaged settings file is kept as a .broken copy instead of being
  overwritten.
- Search snippets keep text after a "<" and show special characters
  correctly.
- MCP HTTP connections follow redirects only within the configured
  server.
- The MCP approval card says when a call's arguments are longer than
  shown.
- MCP server names may no longer contain "__" or end in "_".
- MCP server arguments with special characters (e.g. "&" in an address)
  are passed on intact on Windows.
- Search services with an API key no longer follow redirects.
- MCP server addresses are checked more strictly.
- A file that was staged and then edited again now also appears under
  "Changes", so the newer edit can be staged. Note for merging: the
  one-line change in SourceControlView.svelte (the `unstaged` filter,
  line 27) is the only view edit; without it the new flag has no effect.
  If the stage/discard work rewrote that line, keep `e.unstaged` as the
  filter.
- The diff now shows for files in folders like `src/routes/[id]/`.
- Very large diffs are cut off reliably instead of loading in full.
- Clicking a new, untracked file shows its content as added lines.
- Pull no longer merges a different branch when the tracked branch was
  deleted on the server.
- A merging pull asks to commit or unstage staged changes first instead
  of putting them into the merge commit.
- A pull without a configured git identity fails before it changes
  anything.
- The first commit of a freshly initialised repository can be made in the
  source-control view.
- SSH remotes fall back to the ssh-agent when the key file is not
  accepted, and fail with a clear message instead of hanging. Not done:
  "agent first". The existing comment records a live finding that an
  empty agent breaks the connection, and whether a key with a passphrase
  reaches the fallback depends on libssh2 — both need a real server to
  verify.
- A mistyped GitHub token no longer replaces the working one.
- The issue list shows issues also when the newest entries of the
  repository are all pull requests.
- The pull request list loads for repositories with many open pull
  requests.
- The base branch of a pull request can be picked in repositories with
  more than 50 branches. Not done: "more comments exist" needs a place in
  the UI.
- Importing the login of the GitHub CLI takes the one for the configured
  server.
- The repository page recognises origins written as `ssh://…`. Open for
  the view owner: `RepositoryView.svelte` still calls
  `githubRepoOrigin(path)` without the base URL, so the host check is not
  active yet.
- A site the user allows opens on the first try, also when the preview
  was not running yet.
- Switching the preview back to desktop also restores the desktop browser
  identification.
- Opening another `#/route` of the page already shown no longer waits 15
  seconds.
- A missing project file is reported as missing instead of asking to
  allow a site of that name.
- Leftover preview browser profiles of a crashed run are cleaned up. Not
  done: the sweep on Linux/macOS — a second running instance could own
  such a folder there.
- Closing the preview while it is still starting really closes it.
- Files with two dots in their name show in the git status and can be
  staged.
- The file tree and git status keep updating while a build or install is
  writing files. Not done (frontend stores, not in this area): showing
  the failure in the status line (`ui.svelte.ts` swallows it), and the
  project check of the payload in `git.svelte.ts`.
- Times in the log file are marked as UTC.
- The preview's site check for the assistant was tightened.
- Audit: a missing `cargo audit` or clippy is shown as skipped instead of
  as a failed check.
- Audit: pip-audit now checks the project's requirements.txt instead of
  the Python environment it is installed in.
- Audit: ruff findings are listed again with current ruff versions.
- Audit: appending to a report that cannot be read no longer replaces it;
  the run is written to a new file.
- Audit: the report file is handled more strictly.
- Skills: a reference document of a switched-off skill no longer blocks
  the same-named document of an active skill.
- Skills: paths in the library are shown without the `\\?\` prefix,
  sources by their folder name.
- Skills: a single registered file is a skill of its own no matter in
  which order sources were added.
- Rules: deleting the global rules file no longer brings the old rules
  back.
- Rules: the note about moved global rules is shown as a note, not as an
  error.
- Editor: text typed while a save is running is no longer treated as
  saved.
- Explorer: open tabs follow when their folder is renamed.
- Projects: switching quickly between two projects can no longer show the
  wrong file tree.
- Source control: the diff always belongs to the selected file.
- Preview: faults of a page that keeps failing are handed to the model as
  well.
- Settings: chat, editor and image viewer can no longer be switched off
  (it left buttons without effect).
- A message typed while the history was being compacted is no longer
  lost, and a message added to a running turn is no longer sent twice.
- Stopping a chat turn from the agents view now ends it in the chat as
  well.
- The context display after a turn with many tool calls shows what the
  next turn really carries; needless compactions and wrong "still near
  the limit" notices are gone.
- A screenshot in a chat no longer makes the context display jump far
  over 100 % or forces an early compaction.
- When the selected model cannot read an attached file, the chat now says
  that it was not sent.
- A message that could not be sent stays in the message box instead of
  disappearing.
- A refusal reason typed for one approval card no longer carries over to
  the next card.
- If an answer to an approval or question card does not get through, the
  card comes back instead of leaving the turn waiting.
- Links in answers open in the system browser.
- Commit graph: long branch lines no longer vanish while scrolling.
- Explorer: the project folder itself can no longer be renamed, deleted
  or dragged by accident.
- Renaming a folder keeps the open files inside it pointing at the new
  path.
- Provider dialog: saving a key and unlocking the vault now say whether
  it worked.
- Rules page: character counts are current, also when it is the first
  page opened.
- Agents: clicking a finding with an absolute Windows path opens the
  file.
- Source control no longer shows the previous project's diff and messages
  after a project switch.
- Commit graph: no mixed-up or duplicated history after a project switch
  or a new commit while scrolling.
- Commit comments load reliably when clicking through commits quickly.
- A failed comment load no longer shows under another entry.
- Repository page: correct connection state while loading and after
  connecting in the sidebar.
- Pull request and issue comment drafts survive a tab or row change.
- Preview: pasting text into a page works.
- Preview: releasing the mouse outside the picture ends the drag on the
  page.
- Branch selector shows the real branch after a refused switch.
- Dialogs no longer close when a text selection ends outside them.
- Tools: a registered server can be removed while it is online.
- GitHub: success messages are no longer red; repositories of the same
  name from different owners are told apart.
- Skills: correct tooltip on group switches, no empty list after removing
  a source, no preview flicker.
- Project rail: after undoing the latest change an older one stays
  visible and undoable; cancelling an undo keeps the tab.
- Two wrong texts in the provider dialog and on the rules page corrected.
- Settings: search finds all rows; search-service errors are visible.
- Journal: the command filter includes remote and desktop actions; new
  filter "Other".
- Rules page: "create" and "open" are right after a project switch.
- Pull request form: a freshly pushed branch appears after refresh.
- Explorer: dropping a file on its own folder no longer reports an error.
- GitHub: a refused repository creation shows the reason.
- Audit runs npm, pnpm and yarn on Windows; the stages were skipped as
  "tool not installed" although the tools were there.
- A turn stopped before its first word no longer breaks the conversation
  on Claude; the empty answer it left made every later request fail.
- MCP servers are saved when a field is left, not while typing, so a
  half-typed command or address is never started or called.
- An invoked skill that could not be loaded no longer drops silently:
  when a `/skill` is unreadable, empty or does not fit the skills budget,
  the status bar names it.
- Cloning over https works: the git library was built without TLS, so
  every https clone failed with "there is no TLS stream available".
- Switching branches keeps local changes: a changed file that is the
  same on both branches is no longer reset by the switch.
- A merge conflict can be finished in the app: conflicted files can be
  staged once they are resolved, also when the resolution is to delete
  the file; the commit then concludes the merge.
- Existing files are edited where they are: a project file at the root
  whose name starts with debug, tmp, probe or scratch is no longer
  redirected into `.norn/`; only new scratch files park there.
- Fetched pages keep their tables: table rows reached the model empty;
  they now arrive one row per line with their cells.

## [0.39.0] - 2026-12-20

### Added

- **Search services to choose from** — web search can ask Brave, Tavily,
  Exa, an own SearXNG, DuckDuckGo, Marginalia and Wikipedia through their
  APIs. Each one is switched on or off on its own and put in order under
  Settings → Tools & Permissions, with a key or address where it needs one
  and a Test button. A search takes the first service that returns results,
  so a blocked or used-up one falls through to the next. DuckDuckGo and
  Wikipedia are on from the start.

### Changed

- **A tool call cut off at the output limit ends the turn at once** —
  local servers send nothing while the model writes a call, so each of
  the two silent retries could take minutes and write the same oversized
  call again. The turn now ends on the first cut-off and says why, and
  its Continue asks the model for smaller steps.
- **Inline code is refused in manual mode** — `node -e`, `python -c` and the
  like (also inside `cmd /c`) no longer raise an approval card that can
  never be allowed for good: the model is told at once to put the code
  into a project file and run that, which runs without asking once the
  project's commands are allowed. Auto mode is unchanged.

### Fixed

- **Work time rows stay readable** — the calls, the failures and the time
  sit in fixed columns, so a long label such as "Writing files" is no longer
  cut off, and only the failure count is red, not the whole row.

## [0.38.0] - 2026-12-19

### Added

- **A dot beside the model shows whether it answers** — green when the chosen
  model's server answers, red when it does not (the reason on hover), grey
  while checking. Checked when the pick changes, when the window comes back,
  and once a minute.
- **The tools page shows what a ComfyUI server holds** — its diffusion
  models and checkpoints, read from the same lists image generation
  uses, instead of only "connected".
- **Work time per chat** — the project rail shows how long the model
  worked in the open chat and on what: thinking and answering, writing
  files, commands (with their failures), research, reading and searching,
  the preview, and the time cards waited for you. Turns from before this
  change count their calls only.

### Changed

- **Memory belongs to the project** — every chat in a project reads and
  writes one memory doc, so what worked once (how to reach a machine, how to
  build, test or start the project) is there in the next chat too. The model
  notes only what worked, never a secret. A chat's own doc from before folds
  into its project's doc on first use; a chat outside a project keeps its own.
- **The model runs its own checks from a file** — the command tool's
  description tells it to write a check or helper into the project and
  run it by its path: inline code (`node -e`, `python -c`, a script in
  `cmd /c`) asks on every call, a project file runs without a card once
  the project's commands are allowed.
- **One live line while the model works** — waiting for the model looks
  like the thinking line (spinner, the same place) and its clock runs on
  when the model starts thinking instead of restarting at 0:00.
- **"Always allow" for a machine holds for the project** — ssh, Remote
  Desktop and requests into the own network to one destination are kept
  per project folder, so a new chat or a restart no longer asks for the
  same machine again. The project rail lists them under Access, each with
  a revoke. PowerShell as a whole and chats without a project stay
  per conversation.

### Fixed

- **Creating the global rules file on the Rules page works on a fresh
  machine** — it also creates the missing `~/.agents` folder, and a create
  that fails says why instead of ending in "cannot resolve path".

## [0.37.3] - 2026-12-18

### Fixed

- **A turn that paused on context no longer ends mid-task without a
  finishing message** — the backend pause guard counts the turn's whole
  in-memory history (all tool rounds of the running turn), while the
  persisted conversation only keeps text messages: tool traffic is never
  stored. A long build turn paused at 85% on its tool output, then the
  frontend compaction saw the persisted history "already fit the keep
  budget", refused to resume, and the task simply stopped — the user had to
  type "resume" by hand (report 2026-12-18, a 61-round phase). A failed
  pause-resume now checks the fresh estimate of the persisted history:
  below the pause level a fresh turn cannot re-pause, so the task continues
  without compaction; at or above it the turn still stops (the livelock
  guard). The resume note no longer claims the history was compacted when
  it was not.

## [0.37.2] - 2026-12-17

### Fixed

- **Draft reply hints can no longer speak another language than the question
  they answer** — the model kept appending German `<norn-reply>` drafts under
  English questions despite the interface-language instruction (report
  2026-12-17). A draft whose language plainly differs from the question's is
  now dropped instead of shown as a wrong-language hint; same-language
  drafts are untouched.

## [0.37.1] - 2026-12-17

### Fixed

- **Auto-compaction no longer misreads attachment-heavy histories** — the
  keep-budget walk counted message text only while the trigger counted the
  attachment payloads the wire really carries, so a history that was 87% full
  (mostly pasted screenshots) "already fit the keep budget": the summary was
  thrown away and the turn stopped with the misleading "nothing to replace"
  line. One char count now serves trigger, pre-check and keep boundary, and a
  replaceable portion that holds only failed messages is superseded by a
  canned one-liner instead of aborting the compaction.
- **Compaction retries are no longer suppressed where they are needed most** —
  above the 85% pause ratio the 10% re-fire margin steps aside and the next
  send compacts again (a cycle stop keeps an unrecoverable history from paying
  a summary turn on every send), so a resume no longer lands on a turn that
  runs over 100% context.
- **The mid-turn pause guard no longer trusts a truncated server count** —
  the enforced estimate is floored by the raw payload estimate, so a server
  that under-counts or truncates the prompt cannot let a turn run over budget
  on a degraded prompt.
- **Stuck detection catches successful no-progress loops** — identical calls
  returning identical results (180 polls of a finished background command,
  each line rendered blank) now reach the self-analysis / user-decision path;
  polling a still-running command stays a legitimate wait, and poll lines show
  the polled command's id instead of blank text.

## [0.37.0] - 2026-12-15

### Added

- **An attached picture can become a file** — the model can save a picture
  the user attached into the project (`save_attachment`, asks like a
  write), so commands and other tools can work on it. Until now an
  attachment was only something the model could look at.
- **Symbols in answers can be turned off** — a setting under General. On (as
  before), the model puts an emoji in front of each heading; off, it writes
  without emojis and headings carry the studio's own mark.
- **The model can open an ssh connection by itself** — the host names of the
  user's ssh config and the names of their key files are part of a turn that
  may run commands: names only, written `~/.ssh/<name>`, so neither the home
  folder nor the account name is sent, and no key is read. The model calls
  `ssh <name>` or `ssh -i <key file> <host>` instead of asking the user to
  type the command; without a user name ssh logs in as the user of this
  computer. For a machine it has no address for it asks instead of guessing
  names. A setting under Tools &
  Permissions turns it off.
- **An attached picture opens large** — a click on its tile in the chat or
  the composer shows it over the window; a click or Escape closes it.
- **Reading view in the chat** — a setting under General: a narrower column
  in the middle, slightly larger text and more air between paragraphs and
  list items.
- **Answer in a frame, as a setting** — Settings > General decides whether the
  finished answer sits in its frame (default) or reads as plain text.

- **Run a command of the chat** — a block of commands in an answer has a Run
  button: it runs in the terminal, in the project's folder, and the result
  comes back to the message box.
- **The terminal takes commands** — a line to type one, run again, copy,
  search the output, and hand the marked output (or its last lines) to the
  message box. It lists the commands of the open project; a long row scrolls.
- **Show the model what you mean** — the preview hands a picture of the page
  to the message box, or an element picked with a click (framed while the
  mouse moves; selector, tag, text).
- **Faults of the page** — console errors and failed requests of the
  previewed page show behind a `!` in the preview's bar. A fault the user
  runs into goes straight to the model: a turn starts that carries the
  faults as a file, once per fault. Settings > Tools & Permissions turns it
  off, as does the switch behind the `!`; an earlier choice carries over.

### Changed

- **The approval card shows the command as one line**, as it would be typed,
  instead of one quoted word per row.
- **A denial can say why** — a line next to Deny goes to the model with the
  refusal, so it can take another way.
- **Requests to a computer of the own network may be remembered** — `curl`
  to localhost or a private address written as numbers, with no flag that
  saves, follows elsewhere or reads a file (throwing the answer away with
  `-o NUL` and printing the status with `-w` are fine), offers "Always allow reading
  from <address>", and for a request that sends something "Always allow
  sending to <address>". It holds for that computer for the rest of the
  conversation. Every other `curl` still asks each time.
- **SSH, PowerShell and Remote Desktop may be allowed for a conversation** —
  their card offers "Always allow SSH to <destination>", "Always allow
  PowerShell" and "Always allow Remote Desktop to <computer>". Without that
  they still ask each time; an `ssh` line with forwarding, a jump host, a
  config or a ProxyCommand never gets the button.
- **An `ssh` command never waits for a prompt** — it runs with
  `BatchMode=yes` (shown on the card): without a working key it fails at once
  instead of hanging on a password prompt nobody can answer.
- **`ssh -i <key file>` is no longer blocked** — ssh logs in with the key,
  nothing reads it out. It asks like every ssh command. A key file anywhere
  else in a line (a remote `cat`, a ProxyCommand, `scp`, another program)
  still blocks it.
- **A blocked ssh command says what works** — the model is told how a key
  file may be named and that a host that is set up needs none.
- **Sessions sit a step in from their project** in the session list.
- **The no-tool-use guard only holds an answer that reports work** — an
  answer without a tool call is held for a second round (and marked "no tool
  use") only when it says it checked, found, changed or started something. A
  plain reply ends as it is, without a second round and without a "no tools
  used" statement.
- **A running answer flows evenly** — a model delivers its text in uneven
  bursts, and the chat showed each burst as it came. The text now appears at
  a steady pace and catches up gently when the model is faster; the finished
  answer shows whole at once. With "reduce motion" set in the system, the
  text shows as it arrives.
- **The line of running tool calls holds still** — while a turn runs, the
  line always carries the newest call and keeps its height and width; it
  used to grow, wrap and shrink with every call.

- **The side column has tabs** — the project overview, changed files, the
  web preview and the terminal share one column with a tab strip on top and
  one width. Preview and Terminal keep their places, toned down while empty;
  a dot on a tab tells a loading page, a running command or a fault. The
  column folds to a narrow rail of the same pages; a column the user folded
  stays folded. Each project comes back with the tab it showed last. The
  bottom terminal panel and the Terminal/Preview toggles in the status bar
  are gone.
- **A changed file opens as a tab** — a click on a file under Changes shows
  its diff at full height, with undo and the way into the editor.
- **The preview's bar is one row of the column's height**; Desktop/Phone is
  one switch. The address offers the page the project showed last.

### Fixed

- **A conversation no longer breaks on llama.cpp's media marker** — once the
  model had read the server's own properties, a vision model's server took
  the marker in the text for an image and refused every request with
  "Failed to tokenize prompt". The marker now goes out spelled apart.
- **The proposed reply is the user's answer** — it is offered only after an
  answer that asks something, and the model is told to leave it out when the
  line would be its own words. A report no longer ends in a draft that reads
  as the model talking.
- **No empty bubble under a turn** whose last message held nothing but the
  proposed reply.
- **Right-click works again in text fields** — the app-wide suppression of
  the webview menu (it carries "Reload") also took cut, copy and paste away
  from every field one types in. Fields keep their menu now.
- **Marked text can be copied with a right-click** — a menu of the app's
  own with "Copy", anywhere in the window.
- **A turn waits for a free model slot** — when every slot of a provider was
  in use, a new turn failed with "provider busy". It now waits its turn and
  starts as soon as a slot is free; Stop ends the wait.
- **A reload no longer leaves a turn behind** — a turn still running when
  the window reloaded kept its model slot with nobody to answer it. The
  freshly loaded window stops such turns.
- **The chat can be scrolled while the model writes** — a fast stream pulled
  the list back to the bottom before a scroll got anywhere. Scrolling up by
  wheel, keys or scrollbar now releases it at once; the very bottom (or
  "jump to latest") pins it again.
- **Several attached pictures are told apart** — the model gets their order
  and names and refers to them by number instead of "top" and "bottom".

- **Quotes inside a `cmd /c` line reach cmd as written** — a command like
  `cmd /c "dotnet build \"My App.sln\""` no longer fails on Windows.
- **An absolute path into the workspace is accepted** by the file tools as
  the relative path it names; any other absolute path gets an answer that
  says how to name the file.

## [0.36.3] - 2026-12-14

### Fixed

- **The project rail follows the open chat** — the changes list and the
  created-files list now describe the conversation that is open instead of
  every project's cumulative history: switching to a new project no longer
  shows the previous project's changes (which survived restarts because the
  recorded changes are persisted), and the sums/undo match what the open
  session actually did (user report 2026-12-14).

## [0.36.2] - 2026-12-13

### Changed

- **Answer headings carry their topic icon again** — the system section now
  asks the model for one fitting emoji in front of every section heading
  (the chat renders it as the heading's icon, the way older answers read),
  and the studio's pilcrow fallback for plain headings is drawn from an
  inline mask copy that survives every engine instead of vanishing or
  thinning to a hairline (user report 2026-12-13).

## [0.36.1] - 2026-12-13

### Changed

- **Dependency updates** (dependabot): npm — `@types/node` 26.6.12, `vite`
  8.4.2, `@sveltejs/kit` 3.5.2, `marked` 18.4.1; cargo — `env_logger`
  0.11.13, `tokio-tungstenite` 0.30.0, `base64` 0.23.1; GitHub Actions —
  `upload-artifact` v7, `download-artifact` v8.

## [0.36.0] - 2026-12-13

### Fixed

- **The Projects page no longer dies on a file written in two chats** — the
  project rail deduplicates changed files per workspace group, not per
  conversation: the same file written in two conversations of one workspace
  produced a duplicate key in the rail's file list, which Svelte refused to
  render and dropped the whole page onto the error page (user report
  2026-12-13).

### Added

- **The commit graph tells the GitHub story too** — remote-tracking heads
  now decorate their commits alongside local branches and tags, so the
  Repositories page shows where the remote actually stands per commit
  (chips refresh after a fetch), and an open-pull-requests strip sits above
  the graph listing the repo's live PRs; clicking one hands over to the
  Pull requests tab (user ask 2026-12-13).

## [0.35.1] - 2026-12-13

### Added

- **Fabricated prose never reaches the screen** — when the fabrication
  guard holds a turn, the hallucinated narration that streamed before the
  hold is voided on screen: the draft answer drops and the user sees the
  working process that follows, never the hallucination standing in for
  it (user report 2026-12-13).

### Fixed

- **The strip no longer saws up-and-down between turns** — the growth
  reference is now the first ANCHORED backend estimate instead of round 1's
  raw chars/4 guess, which ran ~2.6x high on dense conversations (the test
  chat tokenizes at 10.4 chars/token) and dropped back at every turn-end
  re-anchor (user report 2026-12-13). Growth now rides a true-token basis,
  so the strip moves with the real context.

### Changed

- **The chat's final report sits in a bubble again** — the settled final
  summary message renders inside a bordered panel bubble; the streaming
  narration stays flat outside it (user ask 2026-12-13).
- **Headings carry an icon** — a Strato pilcrow mark precedes headings
  without the model's own emoji, so sections scan at a glance in long
  answers; headings that already start with an emoji keep it.

## [0.35.0] - 2026-12-13

### Added

- **No-tool-use flag & fabrication guard** — a turn that ends with zero
  tool calls while tools ARE available now carries a subtle "no tool use"
  mark on the reply bubble (the completion event reports the turn's round
  count and tool availability), and such a turn is held ONCE with a nudge
  to do the real work or state plainly that no tools were used. A turn
  that only narrated work it never did (user report 2026-12-13) is now
  caught in the loop AND at a glance.

### Fixed

- **The context strip no longer looks "reset" at turn end** — during a
  turn the live estimate blends the conversation's calibrated base with
  the backend's wire-estimate growth instead of showing the raw chars/4
  guess that jumped down when the turn-end calibration re-anchored (user
  report 2026-12-13). The backend estimate now anchors on the provider's
  real input tokens in BOTH directions: dense content stays inflated no
  more (it read as lost content), sparse content no longer under-estimates
  (the 85% pause could fire late).

## [0.34.1] - 2026-12-13

### Fixed

- **KV pool-mode verification** — the live slot budget reconstructs the
  server-wide context as window × slots, valid only when the server shares
  ONE dynamic KV pool (`--kv-unified`). The per-slot `n_ctx` that `/slots`
  reports now verifies the mode on every measurement: a static-split server
  — or an unverifiable measurement on a multi-slot record — refuses the
  occupancy adjustment and keeps the conservative static posture, so a
  single conversation is never budgeted against a pool the server does not
  share.

## [0.34.0] - 2026-12-13

### Added

- **Context-window governor** — local providers auto-probe on save, at
  startup, and after a model change (a fresh probe replaces the probe
  cache; a manual override always wins). A provider whose window is still
  unknown budgets against a conservative fallback floor instead of
  silently disarming compaction — the status strip warns the limit is a
  guess. Live `/slots` occupancy feeds the effective window: the shared KV
  pool divided by the slots actually holding it, minus a compaction
  buffer, capped by the truly free pool.
- **Per-conversation wire window** — every turn is measured by the backend
  pause guard against the window of the server its history actually goes
  to; background queue flushes and paused-turn resumes no longer inherit
  the active chat's window.
- **Overflow defence** — compaction triggers at 70% of the window and the
  backend pauses a turn at 85%; a summary turn the backend pauses never
  applies its partial text and retries once with only the replaceable
  history. Auto-resume stops cycling when compaction cannot free enough
  space, flushes stranded queue messages, and Stop is honoured on every
  path.
- **Capped system section** — the assembled rules/system section rides
  every turn and is capped at 25% of the resolved window; truncation is
  visible to the model (an explicit marker with the omitted character
  count) and low-priority material drops first.
- **Attachments and bounded local generation** — image and file payloads
  count toward the backend token estimate (images flat, files by payload
  length), and local OpenAI-compatible endpoints get `max_tokens=32768`
  so unbounded thinking-mode output cannot eat the slot.

## [0.33.0] - 2026-12-12

### Added

- **Fixed work base** — Settings → Workspace holds a once-set projects
  folder (e.g. `D:\Projects`); "New Project" then asks for a name and
  creates the project folder inside the base automatically. The new
  `project_create` command validates the name, refuses to clobber an
  existing folder, and verifies the result landed inside the base.
  Existing folders from anywhere can still be added through the folder
  dialog.

## [0.32.0] - 2026-12-12

### Added

- **Settings rework** — the settings page becomes a sectioned workspace:
  General, AI & Models, Tools & Permissions, Integrations, Workspace,
  Agents & Rules, Modules and About behind their own sidebar, with a
  settings search and one "All changes saved" indicator.
- **Module settings where they belong** — the local-server scan options
  render under AI & Models and the GitHub server URL under Integrations
  (the module manifest declares the section); the Modules page is grouped
  on/off switches (Core, Workspace, Agents, Integrations) and the version
  numbers moved to About.
- **MCP autosave** — server config saves debounced with no global save
  button; secrets keep an explicit per-row save because they cannot be read
  back. The section starts with an empty state and "Add server".
- **Live status** — GitHub shows a Connected badge, the local-server card a
  "Scan now" button with the last scan's result, and command tools an
  "Asks every time" badge.

### Changed

- Settings controls are switches everywhere; checkboxes and true/false
  dropdowns are gone.

## [0.31.1] - 2026-12-12

### Fixed

- Chat replies and the draft-reply suggestion now follow the interface
  language when the user's own writing does not show another one; the model
  no longer infers it alone (a German draft reply appeared inside an English
  app).

## [0.31.0] - 2026-12-12

### Added

- **Targeted file edits** — the model changes a passage of a file
  (`edit_file`) instead of writing the whole file again, and reads long files
  in parts.

- **See and undo changes** — the write approval shows what would change; a
  finished answer lists its changed files with their differences and an undo.
  The list itself lives in a summary rail on the right of the projects page,
  grouped per project and collapsible, while the chat keeps a one-line pointer:
  a turn with hundreds of changed files no longer pushes the answer's summary
  out of sight. The rail carries the whole project overview: the files the
  model created, the workspace's folders, the rule sources and memory docs
  that steer it, and its write, command and auto-approve state.

- **Project search** — the sidebar searches the text of all project files.

- **Code in the chat** — syntax colours and a copy button; the editor colours
  C#, VB.NET, PowerShell, Java, Kotlin, Go and TOML too.

- **Notifications** — a finished answer, an approval or a question is
  announced while the window is in the background; a setting turns it off.

- **Terminal** — a panel below shows the output of the commands the model
  runs, also of programs it leaves running in the background, and stops them.
  The output stays in memory only and is never saved.

- **Web preview** — a panel beside the chat shows a web page in a desktop or
  phone view, using Edge, Chrome, Chromium or Brave of the system (on Linux
  also as Snap or Flatpak). The model can open, read, click, type and scroll
  through it and sees console errors; with a vision model also a screenshot.
  Local pages are free, another site asks first; the browser runs with an
  empty profile that is deleted afterwards. Opening another project closes it.

- **MCP servers** — tools of outside MCP servers (program or HTTP address)
  are added in the settings; their variables and headers go to the key store.
  Every call asks first, "always" holds for one tool in one conversation.

### Changed

- **Starting programs** — the model is told to start a desktop program
  directly and in the background instead of through `start`, so a crash
  right after the start comes back to it with the error.

- **Auto-approve skips every write card** — with auto approve on, writes in
  the open workspace run without a card, files that can run code or steer the
  project included; each change stays in the journal and undoable in the
  change review. Outside auto mode those files still ask, and the card says
  why; the agent's own working files (`.agent-…`, `.norn/`) never ask.

- **Projects in the sidebar** — the Projects entry opens the project tree in
  the sidebar: every project with its chats, the chats of no project and the
  latest chats not already shown above, with their project; rename, relink,
  remove, import and assigning a chat to a project. The sessions tree is back
  to its first, plain form. While either tree is open the chat has no bar
  above it, only the ⋯ menu in its corner, and the open chat is marked once.

### Fixed

- **Windows test build** — the window-exit hook no longer calls the
  Unix-only program cleanup, which does not exist on Windows; the job
  object already ends background programs there. The Windows test job
  compiles again.

## [0.30.27] - 2026-12-11

### Added

- **Command approval mode** — the rights menu picks how a conversation
  handles commands: guarded (the default) runs the safe and allowed ones and
  asks before the rest, or everything runs without asking and only the hard
  safety floor stops it; per conversation, opt-in.

- **Chat text size** — a setting scales the chat's text in correct proportion
  (small, normal, large, extra large); it applies immediately and is
  remembered. Normal keeps the design's size.

### Fixed

- **Stop ends the whole command on Windows** — the next step of a command
  chain could still start for a moment.

- **Harmless shell reads skip the card — safely** — `grep`, `ls`, `cat` and
  friends run without a card only while every argument stays inside the
  project and no flag hands them a file to write or to read names from
  outside (`tree -o`, `file -f`, `--file=/…`); odd spellings like `=x` fail
  closed instead of panicking.

- **The safety floor guards repositories** — creating one (`git init`) or
  deleting a repository's history (`rm -rf .git`, `del .git/config`) is
  blocked in every mode.

- **The chat history saves to disk** — the history lived in the webview's
  local storage, whose fixed size a history with many images could exhaust
  ("The chat history could not be saved"). It now lives in one atomically
  written file in the config directory; an existing history migrates once and
  frees the local-storage quota.

## [0.30.26] - 2026-12-11

### Added

- **Session tree** — a sidebar view lists every project with its chat sessions;
  sessions can be added and named there, and chats that belong to a project
  are no longer evicted by the 50-chat limit.
- **Live status line** — while the model thinks, writes a file or prepares a
  tool call, the chat shows what it is doing, how much has arrived and for how
  long; a click opens the text as it is being written.
- **Write without asking, per folder** — the write card can allow a folder
  for good, and the composer shows the grant and takes it back. Files that run
  code or steer the project (scripts, build files, git internals) still ask.
- **Run in the project without asking** — building, starting the project's own
  programs and deleting single files can be allowed per folder; deleted files
  are kept and come back from the explorer's folder menu.
- **Overwritten files can be brought back** — every file the model overwrites
  is kept (ten versions), restorable from the explorer's row menu.
- **Journal** — every command, file and web access of the model is recorded
  with the chat, who allowed it and how it ended; secrets are blanked out.
- **Command guard** — destructive commands are refused, harmless reads run
  without a card, everything else asks even while auto-approve is on.
- **Clearer chat transcript** — tool steps show where they happened, folded
  into one line per run; questions and their answers stay in the transcript;
  an interrupted answer can be continued with one click.
- **Calmer chat layout** — one centered column: own messages as bubbles,
  answers as plain text, tool steps as quiet lines; provider and model share
  one picker, and the less used controls moved into one menu.
- **Rename chats in the tab bar** — a double-click on a tab edits its name.
- **Tidier GitHub list** — one searchable row per repository with its last
  push; repositories found on this computer come first and open with a click.
- **Suggested reply** — after an answer the empty input shows the reply the
  user is likely to give; Tab takes it over, typing replaces it.
- **Faster switching between chats** — the session tree lists the latest chats
  of all projects, folds per project and marks chats that work or wait;
  Ctrl+Tab returns to the previous chat.
- **Back where you left off** — the app starts with the sidebar view, project
  and chat that were open last; projects are renamed in the session tree.
- **Permissions menu** — web, commands, writing and auto-approve sit in one
  menu.
- **Answers follow the user's language** — the model is told to write in the
  language it is addressed in.

### Fixed

- **Pull requests from a fork** — the create card takes the branch from any
  GitHub remote of the repository and can target the repository it was forked
  from; the base branch defaults to the target's default branch.
- **Push, pull and merge fixes** — a push the server turns down is reported as
  an error, a pull without diverging work fast-forwards instead of adding a
  merge commit and never overwrites local changes, and committing resolved
  conflicts concludes the merge.
- **Running answers survive closing the app** — progress is saved every few
  seconds, shows as interrupted after a restart, and closing the window while
  a turn runs asks first.
- **Projects survive a restart on Windows** — the registry only accepted POSIX
  paths on load and dropped every Windows project with its remembered chats.
- **Waiting cards are visible** — approval and question cards stay in view
  right above the composer, and the question countdown ticks.
- **Commands work on Windows** — they get the folders Windows programs need
  (builds failed without them), and the model is told which system it runs on.
- **Cut-off answers are visible** — an answer that hits the model's output
  limit says so and can be continued; Claude models get 32k tokens per answer.
- **Waiting cards wait** — approvals and questions no longer expire after five
  minutes.
- **Explorer on Windows** — creating and renaming in subfolders works, and the
  git markers show.
- **Commands on Windows** — builds behind `cmd /c` get the long time limit, a
  stopped command takes along what it started, a started program stays open
  without holding the chat, output keeps its umlauts, and no console window
  flashes up.
- **Dragging works on Windows** — explorer rows and chat tabs can be moved by
  mouse.
- **Explorer** — deleting goes to the system trash, and a broken link no longer
  makes its folder unreadable.
- **Long command output keeps its end** — where a build names its errors.
- **Smaller things** — sentences between two work steps no longer run together,
  more messages follow the app's language, the journal goes back one year, and
  the tests run on Windows too.
- **Chats are kept** — on Windows the app opens only once, and chats that
  cannot be read are set aside instead of overwritten.
- **Context display during a turn** — it counts tool results as they arrive.

## [0.30.25] - 2026-12-11

### Fixed

- **Chat turns work on Windows without `HOME`** — desktop launches there only
  set `USERPROFILE`, so every answer failed with "cannot resolve home
  directory". All home lookups now share one resolver that falls back to it.

## [0.30.24] - 2026-12-11

### Fixed

- **A model call can never hang a turn forever** — the idle timeout bounds
  silence, but a server that keeps the connection open with keep-alive
  payloads never goes idle and never delivers: a turn sat silent for an
  hour until the user stopped it (log 2026-12-11 10:32→11:32). One model
  call now carries a ten-minute wall-clock cap that fails the turn with a
  readable error.
- **`gh` works inside turns like it does in the terminal** — the command
  allowlist carries the session-bus address, so gh finds its stored keyring
  token instead of falling back to interactive browser auth.
- **The macOS universal build compiles again** — the SSH transport's OpenSSL
  dependency had no installation for the cross-compiled Intel target; the
  dependency now vendors OpenSSL per target, so one dmg covers Apple Silicon
  and Intel alike.

## [0.30.23] - 2026-12-11

### Added

- **GitHub SSH key support** — the git2 build now carries the libgit2 SSH
  transport, clone URLs accept the ssh forms (`ssh://…` and the pasted
  `git@host:path` shape, normalized to ssh://), and the repository list
  offers a "Clone via SSH" button per repo that authenticates with the
  machine's identity key or agent instead of the vault token. Command
  children get the ssh-agent socket and non-interactive settings
  (`GIT_TERMINAL_PROMPT=0`, `GH_PROMPT_DISABLED=1`, batch-mode SSH) so a
  `gh` or git child can never hang on a browser or terminal prompt.
- **Create repository** — the GitHub view gets a name + private form that
  creates a repository through the API with the stored token; the name goes
  through the same charset gate as owner/repo slugs.

## [0.30.22] - 2026-12-11

### Fixed

- **Malformed tool-call arguments no longer poison the history** — a streamed
  tool call can carry arguments that never formed valid JSON (a stray
  backslash swallowing the closing quote). Stored verbatim, llama.cpp's
  template re-parses them and 500s on every later request within ~30 ms at
  the same column, so the parse retries could never succeed and the turn
  died. Unparseable arguments are now stored as an escaped JSON string
  wrapper: the history stays parseable, the model still sees what it sent,
  and the tool error keeps driving the fix.

## [0.30.21] - 2026-12-11

### Fixed

- **Stuck detection counts rounds, not bursts** — a single round holding a
  burst of instant argv rejections (a small model embedding raw code in
  argv: 34 refusals in 21 ms) counted as dozens of "failing actions" and
  failed the turn as stuck after two self-analysis rounds. The failing
  trigger now counts consecutive all-fail *rounds* (four), and a round of
  pre-execution refusals is one round. When a failing round is dominated by
  malformed arguments, the self-analysis note now tells the model to write
  the code to a file and run it instead of putting it in argv.

### Added

- **The stuck escape actually asks the user** — after the self-analysis
  rounds pass without progress the turn no longer fails with a message that
  only says a decision is needed; it parks a decision card (the ask_user
  mechanism): "Try a different approach", "Skip this step and continue",
  "Stop the task". An answer resumes the turn with the stuck counters
  reset; Stop or an unanswered question ends the turn.

## [0.30.20] - 2026-12-11

### Changed

- **Narration renders flat while it appears** — during a running turn every
  narration block now sits as a flat transcript line as it streams in; the
  live view used to move the trailing prose block into the bubble, so a long
  narration streamed entirely inside the bubble until a tool call arrived and
  only went flat afterwards. The bubble is now only the settled final report
  of the finished turn.

## [0.30.19] - 2026-12-11

### Changed

- **Failed commands are data, not conclusions** — the system note for turns
  with command tools tells the model that an HTTP 4xx/5xx response proves the
  host IS reachable (user-agent filtering, rate limiting or auth) and hands it
  a user-agent rotation to fall through (honest bot UA, then a Chrome, then a
  Firefox UA) before calling a resource unavailable; only DNS/connection
  failures mean unreachable. The log showed a Cloudflare 403 on curl's default
  user agent read as "crates.io unreachable".
- **The queued status notice retires by itself** — "Queued — sends when the
  current turn ends" no longer stays in the status bar after the queue
  actually drained (flush on turn end, or retired by a mid-turn injection);
  it cleared only via a manual close.

## [0.30.18] - 2026-12-11

### Fixed

- **The mid-turn compaction guard now sees the window** — the resolved context
  window was computed frontend-only, so the runner's pause never fired and a
  long turn ran until the provider itself answered `500 Context size has been
  exceeded` (the log showed five auto-continues, ~576 rounds, then the server
  error). The store now passes the resolved window with every turn.
- **Stuck loops self-analyze, then stop** — a degraded model repeating the
  same action while results fail (or six consecutive failures) gets a
  self-analysis instruction: restate the goal, list what failed, name the root
  cause, take a different step. Two analyses without progress fail the turn
  with a readable message instead of looping forever.
- **The "no room" compaction dead-end no longer blocks the chat** — when the
  in-context history fits the keep budget but the baseline-anchored estimate
  still crossed the trigger, the baseline (which had counted the previous
  turn's transient tool results) is re-anchored to the real payload and the
  note stays informational instead of a persistent red error.

## [0.30.17] - 2026-12-11

### Fixed

- **Compaction runs before the window is over, not after** — a long turn
  grew past the context limit mid-work because the 80% trigger was only
  checked between turns; the run stopped over the top with "compacting
  before the next reply" showing. The turn loop now estimates the history
  before every model call and, on crossing the trigger, pauses itself
  (`context_paused`); the frontend compacts the history and auto-resumes the
  task, so long work continues instead of stalling. A Stop click still ends
  it for a manual resume.
- **Flat feedback text carries the bubble's typography** — prose outside the
  bubble fell back to the 16 px default and read as a different font; it now
  renders at the bubble's 13 px / 1.5, and the markdown `pre`/`code` styles
  apply to it as well.

## [0.30.16] - 2026-12-10

### Fixed

- **The running-command hide feature is back** — tool activity collapses to
  one human-readable line (latest command, count, status) outside the bubble;
  clicking expands the full log in the monospace command font. Same layout in
  the live turn and in persisted history, and the flat transcript's command
  rows are monospace again.
- **Build commands no longer die at 30 s** — the wall-clock kill bound was
  uniform; `cargo build`/`cargo test` were killed mid-compile (twice in one
  session) until the model gave up. Compilers, test runners and package
  installs now get 10 minutes; everything else keeps the 30 s bound, and dev
  servers stay on it too.
- **Turns stop ending on a crashing tail** — when the model tries to wrap up
  with a plain-text answer while its tool results are still failing, the turn
  is held and it is nudged to fix-and-retry (bounded at two nudges per turn,
  and it may still end by telling the user what it needs). A mid-work stop
  after crashes no longer happens silently.

### Changed

- **Scratch files stay out of the project root** — root-level writes named
  `debug*`, `scratch*`, `probe*`, `tmp*` (besides the `.agent-*` prefix) are
  redirected into `.norn/` like the other working files, and the scratch
  convention note names debug programs explicitly.
- **One log file per run** — every app start moves the previous run's log
  aside as `norn-studio-<timestamp>.log`, so the active file is a clean split
  per start/version; rotated files are kept, never deleted.

## [0.30.15] - 2026-12-10

### Changed

- **The persistent log keeps the turn lifecycle** — the file sink now records
  the app's own crate at info+ while the console stays at warn, so a turn
  that ends midway is diagnosable from the log alone (`turn ends: model
  answered without tool calls`, `turn done after N tool round(s)`, the
  round-limit auto-continue notice). The console filter and `RUST_LOG`
  behaviour are unchanged.

## [0.30.14] - 2026-12-10

### Changed

- **Transcript layout for running and settled turns** — process activity no
  longer lives inside the chat bubble: narration paragraphs (each with a
  right-aligned arrival time) and human-readable tool lines render as flat
  lines outside the bubble, and the bubble carries only the final report —
  the trailing prose block. Settled turns keep the same split via persisted
  transcript segments; legacy messages render as before.

### Added

- **Mid-turn messages join the running turn** — a message typed while a turn
  runs now shows as a flat line in the transcript and is injected into the
  running turn at its next round boundary (a new `chat_inject` command plus
  an `injected` event), instead of only waiting as a provisional bubble. If
  the turn ends before the boundary, the queued-message fallback still sends
  it as its own turn, so nothing is dropped.

## [0.30.13] - 2026-12-10

### Added

- **Persistent log for AppImage runs** — inside an AppImage (or anywhere with
  `NORN_DEBUG_LOG`), every event the console sees also appends to a log file:
  `NORN_LOG_DIR` overrides the directory, otherwise the AppImage's own
  `logs/norn-studio.log`. Panics write to the same file. Console behaviour and
  `RUST_LOG` filtering are unchanged.

## [0.30.12] - 2026-12-10

### Changed

- **Live turns read in order** — the streaming bubble shows prose blocks and
  timestamped tool rows in call order (paragraph, tool line, paragraph, …)
  instead of one growing paragraph beside a single tool line and a cursor,
  so progress stays visible during long agentic turns; settled messages keep
  their compact line with the full log one click away.

## [0.30.11] - 2026-12-10

### Added

- **Tool loop auto-continues at the round limit** — reaching the 96-round
  ceiling no longer ends a turn with a manual "continue" request: the loop
  pauses three seconds (visible in the bubble, cancellable with Stop) and
  resumes by itself, so big tasks run to completion without user input.
  Full stops are now reserved for errors, tool-less turns and Stop clicks.

## [0.30.10] - 2026-12-10

### Fixed

- **`generate_image` checkpoint workflow passes server validation** — the
  checkpoint graph's `KSampler` missed the required `model` link, so every
  default-checkpoint render was refused by ComfyUI with "Prompt outputs
  failed validation" from 0.30.5 on; the ming arm likewise now passes the
  encoder node's required (empty) `images` input. All six graph arms were
  re-validated against the live server, and a regression test pins the
  live required-input map so a missing input fails `cargo test` instead of
  the server.

## [0.30.9] - 2026-12-10

### Fixed

- **`generate_image` model lists parse again** — the loader-list parser
  indexed ComfyUI's `input.required` map with `[0]`, which always yields
  nothing, so every server answered "no checkpoints installed" even while
  listing models (broken since the tool shipped in 0.30.5). The parse is
  now keyed by each loader's real input name and pinned by a fixture test
  from the live `/object_info` shape; a failed fetch now also names itself
  in the error instead of blaming the server.

## [0.30.8] - 2026-12-10

### Added

- **`generate_image` covers z-image, flux3-klein and moss** — three more
  diffusion families get built-in graphs, each verified with a live render
  on the gx10 server: Z-Image Turbo (official ComfyUI example workflow),
  FLUX.3 Klein distilled (16 steps, no guidance) and MOSS Cat Tower (model-
  card settings with skip-layer guidance). Family-specific step defaults
  and companion text encoder/VAE pairing included.

### Fixed

- **Companion pairing is strict per family** — the old substring pick could
  pair the qwen unet with the wrong qwen-named text encoder and render
  garbage; a missing companion is now an explicit error.

## [0.30.7] - 2026-12-10

### Added

- **`generate_image` reaches diffusion models** — the tool is no longer
  checkpoint-only: ming and qwen diffusion models (the `diffusion_models/`
  folder) get their own verified workflow graphs with family-specific step
  defaults and the RGBA triggers that keep native transparency. Model names
  resolve against the server's own loader lists; anything else (video
  models, unverified diffusion weights) gets a clear error pointing at
  hand-built workflows instead of a silent guess.

### Fixed

- **Question cards render correctly in the webview** — option rows are
  `role=button` divs with block-level label/description spans instead of
  flex `<button>`s, which the webview mis-measured into overlapping rows.

## [0.30.6] - 2026-12-10

### Added

- **Project-local `.norn/` scratch dir** — agent working files (plans,
  probes, workflow JSON, notes) no longer scatter at the project root:
  `write_file` redirects `.agent-*` writes that sit directly at the
  workspace root into `<project>/.norn/` (`.gitignore` entry appended
  once), and every turn with an open workspace carries the scratch
  convention in its system section.

### Fixed

- Reading the history while a task runs no longer snaps the view back to
  the bottom on every stream event: the pin only follows while you are at
  the bottom, a "Jump to latest" button appears when you scroll up, and
  your own send re-pins to the bottom.

## [0.30.5] - 2026-12-10

### Added

- **Local-tool context + `generate_image`** — every chat turn now carries
  the Tools page's endpoint list (discovered or user-registered). The
  runner adds a system-section note naming each endpoint and its
  capability, so the model stops asking whether ComfyUI & friends are
  reachable, and when a ComfyUI endpoint is present it gains a
  `generate_image` tool: queue the fixed text-to-image workflow on the
  server, poll the render, download the PNG and save it under the config
  dir, returning the local path to the model.
- **Decision cards, dialog style** — `ask_user` gained an optional card
  title and per-option one-line descriptions; the card renders with a
  header row (topic + countdown), the question, radio option rows, the
  free-text "Other…" row and a hint footer.
- **Composer queue while a turn runs** — messages typed mid-turn are no
  longer blocked: they queue (badge + provisional bubble with a "queued"
  chip) and flush when the turn ends; the send button stays next to Stop.
- Tool-round ceiling raised 32 → 96 (a big rename/scaffold turn hit the
  old bound mid-work).

### Fixed

- Settled turns keep the live tool-line look: one row with the last call
  and a count, full log on click — the expanded log no longer re-appears
  inside the answer bubble after the turn ends.

## [0.30.4] - 2026-12-10

### Added

- **Decision question cards** — the model can call a new `ask_user` tool
  with a question and two to four options; the turn parks like an approval
  and a card shows the options as buttons plus an "Other…" line for free
  text. The chosen answer goes back to the model as the tool result, so a
  project no longer stalls on a plain-text question the user has to
  answer in a follow-up message. A timeout lets the model proceed on its
  own judgment.

### Fixed

- **A rejected tool-call JSON retries instead of killing the turn** — when
  the model server (llama.cpp) 500s because the model's tool-call arguments
  are not valid JSON (a giant `write_file` blob broke mid-string in
  testing), the runner now pushes a correction note into the history and
  lets the model re-issue the call, up to two retries; beyond that the turn
  fails with a readable message instead of the raw server blob.

## [0.30.3] - 2026-12-10

### Changed

- **Tool activity during a run is one plain-text line** — the live turn
  shows its latest tool call (name, target, status, step count) OUTSIDE the
  chat bubble instead of a growing log inside it; clicking the line expands
  or collapses the turn's full log, and a new turn starts collapsed. The
  scroll pin follows tool activity, so the view tracks the running command
  instead of waiting for the next text line.
- **The tool loop's round limit rose from 8 to 32** — a project skeleton
  legitimately needs dozens of calls; 8 rounds cut real work short and
  forced a manual "continue". The stop note stays the escape hatch.

## [0.30.2] - 2026-12-10

### Changed

- **"Auto-approve" also covers file writes** — the per-conversation toggle
  now skips the command AND write approval cards (it used to skip commands
  only, so file writes still showed a card even with the toggle on). Still
  per-conversation and opt-in; chats without the toggle stay guarded.

## [0.30.1] - 2026-12-10

### Changed

- **Startup lands on the welcome screen** — the last opened project is no
  longer reopened automatically at startup (that behaviour since the
  workspace phases flashed the welcome screen briefly before jumping into
  the project). The project's session memory — tabs, last view,
  conversation — still restores as soon as it is picked again from the
  welcome shortcuts or the Projects page.

## [0.30.0] - 2026-12-10

### Added

- **Per-conversation approval mode** — a new "Auto-approve" toggle in the
  composer strip (next to Cmd) skips the run_command approval card for the
  whole conversation. Per-conversation, opt-in, default off; file writes
  always still ask, and workflow, audit and compaction turns never enable
  it. The exact-argv "always allow" set keeps working underneath.

### Fixed

- **A turn that stopped mid-tool-loop now says why** — calls the loop never
  ran (round limit, tools off) are announced as "not run" instead of failed
  commands, with a stopped note above the tool log carrying the reason.
  Approval cards count down to the backend's auto-deny, so a parked turn is
  visibly waiting on you instead of silently denying after five minutes.

## [0.29.0] - 2026-12-10

### Changed

- **The global rules file is now `~/.agents/AGENTS.md`** — the same file the
  usual agent tooling reads, instead of a config-dir `global.md`. Existing
  installs migrate once: the old content is copied to the new location and
  the old file is kept; a status note announces the move. The strip's Rules
  menu and "Open global rules file" follow the new path.

### Added

- **Rules page** — a new activity-bar entry (below Projects) lists every
  rule source on one page: the global `~/.agents/AGENTS.md` (path, size,
  truncation and read errors straight from the assembly report, with
  create-and-open when the file does not exist yet), the open workspace's
  `AGENTS.md` and `NORN.md`, and each provider's standing instructions with
  a preview and a jump to the provider editor. Per-scope toggles mirror the
  strip's rules menu; the page is never recorded as a project view.

### Fixed

- **Real token colours in the code editor** — the highlighter now emits the
  stable `tok-*` classes (CodeMirror had been assigning random generated
  class names no theme targeted), and the language map covers Markdown,
  YAML, CSS, HTML/XML, SQL, C/C++ and shell scripts.
- Bumped the `p521` lockfile entry to 0.14.1, clearing the cargo-audit
  advisory (the key vault only uses age's scrypt passphrase path, so the
  flagged signing APIs were never reached).

## [0.28.0] - 2026-12-09

### Added

- **Parallel turns per chat tab** — streaming, the pre-stream send claim and
  parked approvals are per conversation now: several tabs can stream side by
  side, the composer only guards its own conversation, and a queued message
  resumes when its own turn ends (without yanking the view to it). The status
  bar names how many turns run at once; a tab with a parked approval shows an
  amber dot until you switch to it.
- **Chat tab drag-reorder and middle-click close**, matching the editor tabs.
- **Per-project provider/model memory** — whatever the strip resolves to while
  a project is open becomes its remembered default; reopening the project
  re-picks them (only while both still exist).
- **Agents view project filter** — the task list filters by project, or shows
  the chats without one.

### Changed

- The turn runner's race guards are unchanged but now scoped per conversation:
  stop, delete and compaction claim their own conversation's stream, and a
  background queue flush targets the conversation it was typed in.

## [0.27.0] - 2026-12-09

### Added

- **Chat tabs** — the conversation picker becomes a per-project tab bar:
  every conversation you open stays a tab (closed tabs keep their record),
  the active tab shows a dot while its turn streams, and other tabs say so
  until Phase 4c lifts the one-stream-at-a-time rule. New chats land in the
  current project; tabs persist per project in the session memory.
- **Project chat lists** — the Projects page expands each project into its
  chats (title, last activity, open, delete) and adds a Global group for
  legacy chats with open, assign-to-project (confirm) and delete.
- **Conversation delete with cleanup** — deleting a conversation (its only
  door is the Projects page) offers to remove the memory doc and the
  checkpoints it leaves behind; nothing is removed unasked, and a failed
  cleanup keeps the record so the offer returns.

### Changed

- **Watcher events are project-scoped** — `workspace://changed` now carries
  the watched path and the UI drops events from a previous project, so a
  fast project switch no longer reloads the wrong tree.
- **Conversation cap protects live chats** — eviction never drops a
  conversation that is an open tab, the active chat, or remembered by any
  project session; the cap is temporarily exceeded instead of silently
  deleting something in front of the user.
- Removing or re-linking a project moves its chats into the Global group
  instead of orphaning them.

## [0.26.0] - 2026-12-09

### Added

- **Project workspaces** — folders become projects with their own identity:
  the Projects page (new activity-bar entry) registers folders, renames
  labels, removes entries with a confirm, flags folders that vanished on
  disk and re-links them to a new path. The pre-project recent-folders list
  is offered for import once. The status bar shows the current project's
  name and doubles as the quick switcher.
- **Per-project session memory** — every project remembers its last view,
  its active chat and its editor tabs. Reopening a project (or restarting
  the app) rebuilds exactly that state: tabs are re-read from disk (capped,
  vanished files skipped with a status note) and the chat restored. Startup
  auto-restores the last project; the welcome screen only appears when none
  is remembered.
- **Project-scoped chats** — conversations carry an additive `workspace`
  field: a chat created inside a project belongs to it, its turns run
  against that folder, and the Projects page counts chats per project.
  Legacy chats stay global.

### Changed

- Opening files and tools overlays the chat: closing the last editor tab
  returns to the view that opened the editor (then the project's chat
  surface) instead of the welcome screen; re-clicking a rail button with a
  project open goes to that project's chat surface, and only shows the
  welcome screen when no project is open.
- Switching or closing a project asks about unsaved tabs before the tab set
  is replaced — never dropped silently.

## [0.25.0] - 2026-12-09

### Added

- **Model-managed memory notes** — chat turns get a `memory_note` tool: the
  model itself decides what to remember and appends timestamped bullets
  under a `## Model notes` heading in the conversation's memory doc (the one
  the Memory button opens). Append-only by design — the model never
  rewrites or deletes your content and corrects itself with new notes —
  bounded (2000-char notes, 256 KiB doc cap), written atomically and
  serialized against editor saves, with no approval card. Injection keeps
  your doc's head and the newest notes (middle omitted past the cap) on
  every future turn.

## [0.24.0] - 2026-12-09

### Added

- **Conversation checkpoints (rewind)** — every conversation keeps up to ten
  snapshots in the config dir (atomic writes, bounded docs). A snapshot is
  taken automatically before every auto-compaction and on demand via the
  chat toolbar's Checkpoints popover, which lists timestamped rows with an
  auto/manual chip and message count. Restore rewinds the conversation after
  a confirm; the rewind is itself reversible (the current history is
  snapshotted first) and refused while a turn is running.
- **Per-conversation memory doc** — the toolbar's Memory button opens a
  markdown doc for the active conversation in the code editor; the doc is
  created empty on demand (on by default, zero cost until written). The
  runner injects it into chat turns' system section after rules and skills,
  capped at 16 KiB with a visible truncation note, best-effort like skills.

## [0.23.0] - 2026-12-09

### Added

- **Stack-aware audit pipeline** — the Agents view gets an Audit tab. Stack
  detection reads root markers (Cargo.toml, package.json + lockfile kind,
  go.mod, pyproject.toml/requirements) and derives one fixed-argv stage per
  detected toolchain; the wire carries stage ids only, so the tool surface
  cannot be widened from the UI. Stages run sequentially with per-stage
  timeouts (10 min build-class, 5 min audit-class) and capped output; a
  missing binary shows as "skipped: tool not installed" instead of a
  failure, and a manifest-less workspace degrades to review-only. One
  approval per run via the launch form; stage cards show status chips,
  findings chips that reveal file:line in the editor, and a raw-tail
  disclosure.
- **Chained specialist reviews** — an optional toggle runs the four Phase
  3c review workflows (security, performance, correctness, vulnerability)
  sequentially over the worktree diff; each review is a child task with
  capped findings, cancelled on stop or at the poll cap.
- **Findings report file** — an optional toggle writes the aggregated
  findings to `audit-findings.md` at the workspace root. When a report
  already exists the launch form asks to append (dated `## Run …` sections)
  or start fresh (`audit-findings-<timestamp>.md`); a report over 1 MiB is
  never appended to and diverts to a fresh file.

### Fixed

- **Waiting-approval status on the wire** — the backend serialized
  `WaitingApproval` as `waitingapproval` while the frontend spells it
  `waiting_approval`, so the waiting chip and strip segment never lit; the
  wire now uses snake_case.
- **Stop during a deterministic stage** — a stop click now kills the
  running stage's child within one poll tick instead of leaving it to run
  to the stage timeout.
- **Terminal detail on no-tool-call turns** — a turn that finished without
  tool calls or findings no longer keeps its initial "starting" detail on
  the done card.

## [0.22.0] - 2026-12-09

### Added

- **Specialist review workflows** — a built-in registry (Security review,
  Performance review, Correctness review, Vulnerability scan) with fixed
  English model-facing prompts that live in the backend; the launch form in
  the Agents view sends only a workflow id, so the review surface cannot be
  widened from the UI. A run is a normal turn on any user-picked provider,
  attached to the active conversation, reusing the Phase 3b turn runner
  (governor, cancellation, registry, follow view).
- **`report_finding` tool** — reviewers report findings as schema-validated
  tool calls; a malformed call comes back to the model as a tool error it
  can fix instead of failing the turn. Findings land on the task in the
  follow view as a severity-chipped list (critical / warning / note);
  clicking a chip opens the file in the editor scrolled to the line.
- **Review targets** — the whole worktree diff (per-file diffs against
  HEAD, untracked files ride as full content, capped with visible
  truncation markers and per-entry degrade markers) or a single file.
- **Agents activity-bar entry** — the follow view now has its own rail
  button; before, it was only reachable through the chat strip segment
  that exists while a task runs.

### Fixed

- **Review material assembly** — the git repo and HEAD tree open once per
  run instead of being re-discovered per changed file; the material cap
  now counts headers, capped bodies and degrade markers exactly, and the
  per-file cap scans the file once.
- **Agents empty-state text** — sized like the rest of the view instead of
  falling back to the UA default.

## [0.21.0] - 2026-12-09

### Added

- **Agent follow view** — a new Agents activity-bar entry opens a main view
  with the live task tree: conversation groups, per-task status chips, a
  ticking elapsed timer, the current detail line and the tool log with
  ✓/✕/⋯ glyphs, plus a per-task Stop. The chat status strip carries a
  clickable segment ("N running — <model>", amber "N waiting" while an
  approval card parks) and the app bar keeps the never-freeze signal while
  any task runs.
- **Agent task registry** — the backend keeps a capped registry (finished
  tasks evicted first) and pushes the whole snapshot on every change
  (`agent://tasks`); a view mounting late attaches via `agent_tasks_snapshot`.
  The follow view's Stop routes through the same cancel path as the chat
  strip's, so stop semantics cannot drift.

### Changed

- **Turn runner extracted** — the whole turn (governor booking, key/rules/
  skills assembly, tool loop, approval parking, registry updates, every exit
  path) now lives in `commands/runner.rs` behind `start_turn`/`cancel_turn`,
  so the Phase 3c workflows reuse the exact machinery instead of a second
  implementation. The `chat_stream` IPC wire is unchanged.

### Fixed

- **App-bar activity signal converges** — `setActivity` only reassigns the
  activities array when the entry actually changes; previously a caller
  inside an `$effect` (the agents signal) tracked the read inside and
  retriggered forever (`effect_update_depth_exceeded`).
- **Round-limit calls reach the follow view** — tool calls announced but
  never run (round limit) also land in the registry tool log, closed as
  failed, so bubble and follow view agree.

## [0.20.0] - 2026-12-09

### Added

- **Workspace search tool** — the model can regex-search the opened workspace
  instead of reading every file: gitignore/hidden/binary-aware, capped
  (pattern length, matches, bytes, files scanned) and read-only, so it runs
  without an approval card. The bubble's tool log shows the pattern.
- **Gemini function calling** — the tool loop now runs on Gemini providers:
  tools are declared as `functionDeclarations` and answers are parsed from
  `functionCall`/`functionResponse` parts, the same loop and approvals as
  every other provider.

### Changed

- **File writes ask for approval** — `write_file` now shows the approval card
  (target path + Write / Always allow / Deny); "Always allow" grants writes
  for the rest of the conversation. Read-only tools and search stay
  auto-approved; commands keep the exact-argv allow from 0.7.0.
- **Approval cards carry a class and target** — one card shape for commands
  and writes; the command card still shows the exact argv and cwd.
- **The tool loop closes its own loose ends** — calls the model requested but
  the loop never ran (round limit) are announced and closed as failed in the
  bubble instead of leaving pending chips frozen.

## [0.19.0] - 2026-12-09

### Added

- **Chat attachments** — a turn can carry images, PDFs and text files: paste a
  screenshot (Ctrl/Cmd+V), use the composer's attach or screenshot buttons, or
  drag files onto the window. Images downscale to a quota-safe JPEG (≤1024 px)
  with a small chip thumbnail; sent attachments render as thumbnail chips.
- **Vision capability gating** — a static table (mirrored frontend/Rust) plus a
  per-provider override decides which models accept images; an unsupported model
  refuses the attach with a visible reason instead of a silent drop or a 500.

## [0.18.0] - 2026-12-08

### Added

- **Commit comment box on the repository graph** — the detail pane's
  Comments section offers the same box the Issues tab uses: post a GitHub
  review comment on a pushed commit and the list refetches so it shows up at
  once; unpushed commits instead say that comments become available after
  the push, instead of 404ing or claiming "no comments".
- **Staging deletions** — the delete half of a rename (or a plain delete)
  stages now: libgit2's `add_path` stats the worktree file and failed with
  `NotFound` for a gone path, so the entry stayed an unstaged leftover
  forever; a missing worktree path is staged by dropping its index entry.

### Changed

- **Commit graph follows new history** — commits, checkouts and pulls reload
  the list in place (before, only a workspace switch reloaded it, so commits
  made while the page stayed open never appeared); the selection survives
  when its commit still exists, and remote-tracking names no longer leak
  into the row decorations.
- **SSH push/pull presents the identity key** — with an empty ssh-agent the
  credential callback offered agent-only credentials, libgit2 then had no
  key to offer and the remote dropped the connection ("Failed getting
  response", class=Ssh); the app now offers the first existing default
  identity key the way ssh itself falls back, the agent only when no key
  file exists. Only the key path is handed to libgit2.
- **Dev server on port 1424** — port 1420, the Tauri template default, is
  owned by another local app; a webview resolving `localhost` could load
  the wrong UI. `strictPort` keeps a future clash loud instead of silent.

## [0.17.0] - 2026-12-08

### Added

- **SCM operation feedback** — push/pull/commit/branch-switch results now
  show as a persistent row under the explorer's git bar and in the source
  control pane (the bottom status bar alone auto-cleared after six seconds,
  and the error row only existed in a pane the push buttons are not in);
  write-op errors also go to the status bar, which stays until replaced.
- **Explorer file management (ROADMAP 2.5)** — new file / new folder from
  the explorer toolbar with an inline name row; inline rename and permanent
  delete on every row (hover buttons; delete confirms and is permanent — no
  trash system); drag & drop moves a row onto a directory row, refusing
  drops into a row's own subtree. Open tabs follow renames and moves to the
  new path and close with a deleted subtree (dirty tabs ask first); the tree
  and git markers refresh in place after every op. New backend commands
  (`fs_create_dir`/`fs_create_file`/`fs_rename`/`fs_delete`) with
  non-following-symlink validation, in-flight guards and a refusal suite.
- **Right-click menu on explorer rows** — rename and permanent delete from
  a row context menu (Escape or an outside click closes it), so the file
  manager basics do not depend on hovering.

### Changed

- **Explorer inputs use the app control font** — the inline create/rename
  inputs carried a `font: inherit` shorthand that reset the size to the
  parent's 16px, so they rendered larger than every other input and read as
  a "system default" font next to the 13px app controls.

- **GitHub API errors carry their reason** — a 4xx no longer reports a bare
  status number: GitHub's body message and the first field/code pairs
  (e.g. "Validation Failed — base missing") are appended, capped. The PR
  create card also refuses head = base up front instead of letting the API
  answer 422.
- **PR card picks head/base from the remote's branches** — the two fields
  became dropdowns of existing remote branches (`github_branch_list`),
  prefilled automatically (base = remote main, head = the current branch
  when it was pushed); a head/base that does not exist on the remote is
  rejected by GitHub with 422 "head invalid", and free text invited
  exactly that.
- **PR create card explains a one-branch remote** — when the remote offers
  no branch other than base, head and base can never differ; a hint now
  says to push a feature branch first instead of leaving Create silently
  disabled.
- **Welcome screen** — the heading reads "Recent project folders", and
  each entry shows its folder path under the name in a smaller, muted font
  with an ellipsis for long paths. The path line existed but never rendered:
  the card was a `<button>` with `display: flex` and the path span carried
  `overflow: hidden` for the ellipsis — inside a webview button that stack
  collapses the span to zero height. The card is now a `role="button"` div
  with block spans, which lays out predictably in every engine.
- **Issue rows open an inline detail** — clicking the row shows the issue
  body and its comments (new `github_issue_comments` read path) with the
  comment box inside; previously the only affordance was a tiny icon and
  comments were never displayed at all (live test 2026-12-08: a comment
  posted from the app stayed invisible).
- **PR rows open an inline detail too** — clicking the PR text shows body,
  meta and comments (the issue-comments endpoint answers for PRs as well);
  the globe icon stays as the browser link, next to the clickable row.

### Fixed

- **Push/pull over SSH authenticates through the ssh-agent** — the credential
  callbacks only ever offered the vault token for https, so an SSH remote
  reached libgit2 without credentials and the push failed with
  "authentication required but no callback set; class=Ssh". SSH URLs now
  authenticate through the ssh-agent, falling back to the default identity
  keys — the same chain the command-line ssh uses; https keeps the vault
  token for the configured host, everything else stays anonymous.

## [0.16.0] - 2026-12-08

### Security

- **Symlink escape closed in the model file tools** — the chat file tools
  (`read_file`/`write_file`/`list_dir`) resolved model-supplied paths
  lexically only, so a symlink planted inside the workspace (e.g.
  `docs/secret -> /etc/passwd`) could carry a model-guided read or write
  outside the opened folder. Paths now go through a filesystem guard:
  symlink targets — including dangling ones — are refused, and the deepest
  existing ancestor of a write target must resolve inside the workspace.
- **Clone targets are never symlinks** — a symlink at the clone target
  (even pointing at an empty directory) would have let libgit2 clone
  through it; such targets are now refused up front.

### Changed

- **Phase 2f review pass** — specialist review of every git/credential path
  (vault, git2 credential callbacks, clone target validation, log-leak
  grep, network-path unwrap audit, rate-limit abuse). Everything else came
  back clean; README rolled up to the completed Phase 2.

## [0.15.0] - 2026-12-08

### Added

- **GitHub pull requests and issues (Phase 2e)** — the Repository page is
  now tabbed: Graph | Pull requests | Issues. The PR and issue tabs list the
  open items of the workspace repo's origin remote (resolved backend-side
  from the origin URL, GitHub-style paths only) and carry a create card for
  new pull requests whose head branch defaults to the branch you are on;
  issues open an inline comment box. Every list is capped (50 rows, capped
  body reads per endpoint) and every failure maps to a stable state —
  a rejected token asks for a reconnect, an exhausted rate limit says the
  view is temporarily unavailable — with no retry loops.
- **Commit comments on the graph** — selecting a commit lazily fetches its
  GitHub review comments (cached per sha for the session) and rows show a
  chip with the count once known.

## [0.14.0] - 2026-12-08

### Added

- **Commit graph (Phase 2d)** — a new Repository page in the activity bar:
  the open repository's history drawn as lanes with merge curves, ref chips
  (branches, tags, HEAD) and rows that window as you scroll (500 commits per
  page, loaded on demand). Selecting a commit opens a detail pane with the
  full message, author, date, sha, the tags on it and its changed files
  against the first parent. The graph walks all local branch heads, so side
  branches render as their own lanes; remote refs stay out (the graph is
  local history). The lane layout is a pure, fixture-tested function; the
  frontend test suite runs under `npm test` (node --test, no framework).

### Fixed

- **GitHub and Source Control panes scroll** — the sidebar clips overflow and
  both panes had no scroll of their own, so long repository lists were cut
  off at the viewport edge. Both panes now fill the sidebar height and
  scroll inside it.

## [0.13.0] - 2026-12-08

### Added

- **GitHub connection (Phase 2b)** — a new GitHub pane: paste a personal
  access token (stored in the same vault as provider keys, never leaving
  the machine, never crossing IPC) or import the `gh` CLI credential in one
  click; the verified login is confirmed against the API before the token
  is kept. The pane lists the account's most recently pushed repositories
  with a one-click clone into the open workspace. GitHub Enterprise servers
  are supported through a base-URL setting. Clones authenticate through a
  git credential callback that offers the token only to the configured
  https host; http and ssh clone URLs are refused.
- **Chat: per-chat toggles from the first open** — the Auto-compact / Web /
  Cmd chips no longer vanish when no conversation exists yet: they render
  from the first open and set persisted new-chat defaults that new
  conversations seed from.
- **Source control (Phase 2c)** — a new Source Control pane for the open
  workspace: changed files split into staged and unstaged with per-file
  stage/unstage, a size-capped diff viewer (binary files say so), the
  pull-conflict list and a commit box that commits the staged index with the
  user's own git identity. The explorer git bar gains a branch switcher
  (local branches only; a checkout that would clobber local changes is
  refused with the files listed) plus pull and push buttons. Pull merges and
  never rebases, push is never forced, and a first push records the upstream
  itself. Every write op refreshes the status markers, so tree and panes
  stay in agreement.

- **Git status in the explorer (Phase 2a)** — opening a folder detects a git
  repository: the pane header shows the branch (or the detached HEAD sha)
  with ↑/↓ sync counts against the local upstream ref (nothing is fetched),
  and every changed file gets a colored marker (modified/added/deleted/
  untracked/renamed/conflicted), directories roll up their worst status, and
  deleted names get a strikethrough. Markers refresh live off the existing
  workspace watcher. Repos with submodules or capped status say so honestly
  instead of hiding it. Read-only — commit/push/pull arrive with 2c.

### Fixed

- **`gh` credential import with OS-keyring tokens** — `gh auth token` now runs
  with the session bus address forwarded, so gh builds that keep the token in
  the OS keyring (reached over the secret-service daemon) can be imported;
  before, the cleared environment made gh report "no oauth token found" even
  when the user was logged in.

### Security

- **Phase 0 review follow-ups** — the specialist review of 2026-12-05 is now
  fully landed (see ROADMAP "Phase 0 Review Follow-ups"): narrowed Tauri
  capabilities, cyclic-symlink tree guard, save in-flight guard, save
  conflict detection against external edits, quota-safe settings persistence,
  per-field localStorage validation.
- **Web module security review** (global rule §5, 2026-12-08): no HIGH
  findings — the SSRF guard, DNS pinning, per-hop redirect re-guard and
  parse isolation were confirmed sound. Two MEDIUM findings fixed: the
  page-supplied title/source head fields are now capped at 1 KiB (a crafted
  `<title>` could otherwise push ~2 MB past the 64 KiB text cap into the
  model's context), and guard-time DNS resolution got a 10 s timeout.
- **Guarded link opener**: citation chips now open their URL in the default
  browser through a Rust command that runs the same outbound guard as
  `web_fetch` (http/https only, no embedded credentials, no blocked address
  ranges) before handing the URL to the desktop environment. No Tauri
  capability widening — the guard lives in our own command.

### Changed

- **App identifier** renamed from `dev.aistudio.app` to `app.nornstudio`
  ahead of the first ship; a one-time migration copies anything the new
  config dir lacks from the old one (existing entries win).
- **Explorer tree** is now windowed: 1000-row directories render only the
  visible slice (24 px rows + overscan) instead of the whole list.
- **Editor theme** flips no longer rebuild the CodeMirror view — the chrome
  reads the app CSS variables and dark syntax tokens come from CSS.
- **Settings writes** are debounced (250 ms, flushed on page close).
- **All filesystem IPC** runs on blocking-thread-pool tasks, so a slow
  network filesystem can no longer stall the IPC threads.
- **README** reworked for the 0.10.0 reality (features, gates, status); it
  still described the Phase 0 skeleton before.
- **17 dead i18n keys** removed from both locales (verified against every
  dynamic `t(\`...\`)` construction before deletion).

### Fixed

- **Dark-mode white flash** gone: the theme attribute is applied before the
  first paint.
- **Closing dirty tabs** now asks before discarding, and closing the window
  with unsaved tabs asks first (Rust-side close guard).
- **Saves never clobber external edits**: a file changed on disk since it was
  opened is refused instead of overwritten silently.
- **web_fetch pathological-page guards**: html5ever is quadratic in nesting
  depth and the DOM drop recurses per level, so a hostile deeply-nested page
  could hang or abort the process; extraction now pre-scans nesting (refusing
  above 200 levels), bounds parse time (10 s, blocking thread), and the DOM
  walk is depth-capped with an iterative text collector.
- **Tab close tooltip** shows the dirty state instead of always saying
  "unsaved changes"; status messages can be dismissed from the bar.
- **Extension sniffing** handles dotfiles, Makefile-style names and
  multi-suffix names for mime type and editor language.
- **Skills no longer scan twice at startup**: the shell's startup scan and
  the chat view's `/name` picker preload both walked every source; the
  preload (pruning included) is now the single startup scan.

## [0.10.0] - 2026-12-08

### Added

- **Command tooling (Phase 1f)** — chat turns can now run commands: the new
  `run_command` tool takes an argv array (no shell interpolation), runs it
  with the workspace root as cwd, and returns stdout/stderr with the exit
  code. Every command waits for an approval card in the bubble showing the
  exact argv (one quoted line per argument) + cwd — Run / Deny, or "Always
  allow" for that exact argv for the rest of the conversation. The working
  directory is the opened workspace root, or the home directory when no
  folder is open (the card shows the exact cwd per command). Safety: 30 s
  timeout with kill, 64 KiB cap per output stream, child environment
  filtered to an allowlist (no parent secrets), no stdin/PTY, control and
  invisible-formatting characters refused in argv so the card cannot be
  spoofed. A "Cmd" toggle sits in the composer bar (default on, per
  conversation); Settings carries the global opt-out.

## [0.9.0] - 2026-12-07

### Added

- **Web access tools (Phase 1d)** — chat turns can now reach the internet:
  `web_search` (keyless DuckDuckGo HTML endpoint) and `web_fetch` (page →
  clean markdown-ish text via `scraper`) ride the existing tool loop and are
  default-on for every provider with a tool wire shape (OpenAI-compatible +
  Anthropic). A per-conversation toggle sits in the composer bar next to
  auto-compact; Settings carries the global opt-out. Answers that name URLs
  render them as source chips under the bubble (click copies the URL).
  Outbound posture: http/https only, no embedded credentials, every DNS answer
  checked against loopback/private/link-local/CGNAT/cloud-metadata/
  documentation/multicast/reserved space with the chosen address pinned on the
  connection (no rebind window), redirects capped at 3 and re-guarded per hop,
  download/text/result caps, request timeout, no cookie store, no auth
  leakage. A search backend that challenges or fails degrades to a clear
  retry/fetch hint instead of failing the turn.

## [0.8.0] - 2026-12-07

### Added

- **Skills library (Phase 1c)** — a new main-area module (`core.skills`,
  activity-bar entry) for reusable instruction documents. Register **sources**
  (directories to scan, or single Markdown files); a skill is a Markdown file
  with `name`/`description` frontmatter (optional `group`/`tags`) or a folder
  containing `SKILL.md`. The Markdown files beside a `SKILL.md` become its
  **reference documents** — not library entries, but loadable in chat under
  names derived from their file names. The library view has a group navigation
  rail with available/total counts and whole-group toggles, a searchable skill
  list (sort by group/name), and a Markdown preview pane that also lists the
  skill's reference documents. Delivery is explicit: `/name` in the chat
  composer loads the invoked skill or reference doc for that turn as a system
  section — identical for all providers — after the rules section; the
  per-skill "available" toggle gates `/name` resolution, so a hidden skill
  never reaches the model. Rescans (manual + automatic at app start) prune
  skills whose files were deleted, without touching entries under temporarily
  unreachable sources. Sources and registry live in the app config dir;
  scan/assembly are size-capped with the same posture as the rules and file
  tools.

## [0.7.0] - 2026-12-07

### Added

- **Workspace file tools** — chat turns can now read, write and list files in
  the opened folder (`read_file` / `write_file` / `list_dir`, OpenAI- and
  Anthropic-style tool calling with a bounded tool loop), so a request like
  "build me a status page" creates real files instead of pasting code into
  the chat. Every call shows as a live tool log in the bubble (name, target,
  ✓/✕). Paths are lexically confined to the workspace root; writes are atomic.
- Real **image previews** for in-message thumbnails (double size, click opens
  the built-in viewer); pasting a path into your own message works too.
- The **welcome screen lists the last 5 opened folders** for one-click reopen.
- **Message queue**: the next message can be sent while a turn is still
  running; queued entries carry their conversation and flush when it is
  active and idle. The composer shows a queued-count badge; Stop discards.
- **Filesystem watcher**: any change inside the opened folder (chat file
  tools, external editors, scripts) refreshes the explorer tree in place —
  expansion state kept, no collapse/expand workaround.
- Status line **slot counter updates live** (after send, compaction and stop).

### Fixed

- **Explorer: opening a folder shows its content immediately.** The first
  load mutated the tree node before it entered the reactive state, so the
  list rendered empty until a manual collapse/expand re-read it.
- **Explorer: the folder refresh button refreshes only the folder pane** —
  it used to reload the whole app, kicking you out of the chat and killing
  running tasks.
- **Chat: opening a conversation lands at the last message** and stays
  pinned to the bottom while streaming (or while you are at the bottom);
  scrolling up releases the pin.
- The webview's native context menu (whose "Reload" would reload the whole
  app) is suppressed inside the app window.
- `TESTING.md` (internal testing notes) is untracked; it stays in history
  but no longer ships with clones.

### Changed

- Tools panel: discovered rows carry a **Register** button — one click keeps a
  found tool in the registration list, so later scans keep probing it and an
  offline row (with last-seen stamp) replaces it when the tool dies. The
  manual registration form stays as the fallback for tools the scan cannot
  find on its own.
- Chat now **remembers the last picked provider and the last open
  conversation** across opens; a provider can be marked **Default** in the
  provider manager (the fallback a new chat / first open uses when nothing
  was picked).
- Tools panel **"Use in chat"** now probes the local server's context window
  and slot count (llama.cpp `/props`, Ollama `/api/show`) and caches them on
  the provider record, so auto-compaction is active immediately for local
  LLMs instead of waiting for a manual connection test.
- Incomplete provider records are no longer dropped silently at load (a drop
  plus any later save made the loss permanent): they are **quarantined** in
  storage (`ai-studio.providers.quarantine`) and a status message reports it.
- Tools panel: **host scan** — enter the name, IP, `host:port` or a pasted
  URL of another computer and the scanner probes its well-known AI-tool
  ports (plus the explicit port, if any) and lists everything it finds with
  the same Register/Use actions. Tools on another machine — the common case
  for GPU servers — are now discoverable without typing any URL by hand; the
  security posture is unchanged (one user-named host, fixed port list, no
  subnet sweep, no credentials, no redirects).

## [0.6.0] - 2026-12-07

### Added

- **Local AI Tools Discovery (Phase 1b)** — new `core.tools` module with a
  fixed activity-bar entry:
  - A Rust scanner probes the localhost default ports (Ollama 11434,
    LM Studio 1234, llama.cpp 8080, ComfyUI 8188, AUTOMATIC1111/Forge
    7860, Imagination Studio 7870) and the user-registered endpoints, and
    identifies each server by its distinctive answer: Ollama `/api/tags`,
    llama.cpp `/props` (model list via `/v1/models`), ComfyUI
    `/system_stats`, A1111/Forge `/sdapi/v1/options`, Imagination Studio
    `/api/state` — including its host-allow-list and access-key replies —
    with any OpenAI-compatible `/v1/models` as the fallback. The ComfyUI
    and Imagination Studio response shapes were verified against live
    servers.
  - The tools panel lists one row per discovered server: Connected badge,
    base URL, a detail line (ComfyUI version/device/VRAM, llama.cpp
    context + slots, A1111 checkpoint), the models it serves as chips,
    and an access-key badge. **"Use in chat"** turns a text tool into an
    openai_compat provider — the model list carries into the chat picker,
    re-using a tool updates the same record, and its key travels through
    the provider keyring flow. Generation tools are reported as
    capabilities for the skills/agent layer (Phase 3).
  - **"+ Register tool"** adds custom endpoints (name, base URL, API
    flavor) that every scan probes; the registration list and last-seen
    stamps persist locally, and offline registered tools keep their
    "last seen …" row.
  - Re-scan on demand (button) plus module settings **"Scan when
    opened"** (default on) and **"Auto-rescan while open"** (every
    minute); scans show in the status-bar activity signal.
  - Privacy & security posture: probes touch only the localhost defaults
    and user-registered URLs — never a subnet sweep, no external calls;
    each probe is a single short-timeout GET (2 s connect / 4 s total)
    with no auth headers, no redirect following, a 64 KiB body cap,
    capped model lists and bounded concurrency; API keys are never sent
    during discovery.

## [0.5.0] - 2026-12-07

### Added

- **Context awareness & auto-compaction — all providers** (user addition
  2026-12-06: the local-LLM context point applies everywhere, so compaction
  starts at the right time, before the context is full and requests stop
  working):
  - Every provider gets a resolved context window: a user override on the
    provider record, a heuristic table for the official endpoints (Anthropic
    200k, Gemini 1M, OpenAI by model family — applied only to `api.openai.com`
    itself, never to self-hosted lookalikes), or a value detected from the
    local server (llama.cpp `GET /props`: the server total
    `default_generation_settings.n_ctx` divided by `total_slots` — llama-server
    shares the context across its decode slots; Ollama `POST /api/show`
    context length). Probes are short-timeouted, size-capped and
    sanity-bounded, and never carry the API key; a server that answers with an
    unrecognized response shape is reported as such instead of "found
    nothing".
  - The context estimate is calibrated: the backend-reported `input_tokens`
    anchors the count and the chars/4 heuristic covers the delta since the
    last calibrated turn (replaces the fixed 64k hint).
  - The status strip shows `estimate / window` with a fill percentage and a
    threshold warning.
  - **Auto-compaction (model summary, automatic + visible)**: at ~80% of the
    window a compaction turn asks the model to summarize the history; the
    summary replaces the older messages (the recent tail is kept), renders as
    a distinct centered "Summary" bubble, streams a visible "Compacting
    context…" indicator, and a status message reports what was replaced.
    Per-conversation opt-out in the strip; on failure the history is left
    untouched and the turn proceeds with the error shown.
  - Hardening around the trigger: the summary is capped so one compaction
    always frees enough space (no per-turn re-fire loops), a growth margin
    gates re-compaction, failed turns never enter the summary request, and
    an unknown context window is shown as an explicit "window unknown"
    warning instead of passing silently (auto-compaction inactive).
- **Local-model slot awareness**: the provider connection test also probes
  llama.cpp `/props` for the parallel-slot capacity (`total_slots`) and caches
  it on the provider record when unset (Ollama exposes no slot count — the
  manual field remains the override there). Detected values are reported in
  the test result, never cached silently.
- **Always-visible activity status** (user request 2026-12-06): a status-bar
  "working" signal — spinner plus a label naming the operation — shows while a
  provider connection test, context compaction, or response generation runs, so
  a long operation never looks like a freeze. Overlapping operations are listed
  together, and the signal is cleared from the single stream-teardown point, so
  no exit path can leave it stuck.

### Changed

- Chat screen layout (user request 2026-12-07): the conversation, composer
  and status strip share one centered ~80%-width column; the divider line
  above the input is gone. The composer is now one rounded box holding the
  textarea and a control row (rules chip, provider, model, auto-compact)
  with a round send/stop at its right end — the send glyph is ghost-styled
  (no button background). The status strip keeps telemetry and threshold
  warnings only. The textarea grows with the draft up to 10 lines and
  scrolls beyond that; the auto-compact label matches the bar's 11px strip
  typography.
- Auto-compaction no longer deletes the replaced messages: they stay in the
  conversation, dimmed and marked "out of context", while the summary bubble
  sits at the keep boundary and only summary + recent tail reach the model.
  Estimates, keep budgets and re-fire guards all count in-context messages
  only, so the numbers still match what is sent.
- Chat message avatars and the provider list now show a **per-tool icon**
  (a new llama.cpp head for llama.cpp providers, Ollama, LM Studio) instead
  of the generic protocol chip: "Use in chat" stamps the tool flavor on the
  provider record, a scan re-stamps existing tool providers by URL, and
  un-stamped providers fall back to the flavor of their discovered or
  registered tool — no rescan needed to see the right icon.
- The built-in image viewer gained a **Close** button that returns to the
  view the image was opened from (previously the only way back was the
  activity bar).
- Local image references (`![alt](/path.png)` or a bare path) now render as
  thumbnail chips on **user messages too**, not only model replies — the
  chips open in the built-in viewer either way.
- The status strip rework: the context estimate now shows against the
  resolved window with a fill percentage; the estimate itself is calibrated
  from the backend-reported `input_tokens` instead of a bare chars/4 count.
- The provider connection test runs the model list and the local-server
  probe in parallel, and reports detected context windows / slot counts in
  the result line.
- Ollama probe limitation: `/api/show` does not always expose the server's
  *runtime* context length. The probe trusts a top-level `num_ctx` or a
  Modelfile `num_ctx` (the real configured value) and caches it; when only
  the model's *declared* maximum exists, the test result says so explicitly
  and the value is NOT cached — Ollama's default runtime can be a fraction
  of the declared maximum, and caching it would place the compaction trigger
  past the real overflow point. For those setups the provider override is
  the reliable window.
- A probed Ollama window can be repaired by re-testing after the provider's
  model changed: the stale model-stamped window is replaced by the fresh
  probe result instead of being blocked by the "only cache when unset" rule
  (a manual override stays untouched).

### Removed

- The fixed 64k-token compaction suggestion: window awareness replaces it —
  a provider with no resolvable window shows an explicit "window unknown"
  warning instead of a generic hint.

### Fixed

- Manual slot counts are bounded and floored at save AND load: a value above
  u32::MAX (or a fractional one) previously failed serde's `Option<u32>` on
  every command carrying the provider record, making the provider unusable
  until the record was hand-fixed (Phase 1 audit finding — the same
  boundary class the new context-window guard covers).
- A probed Ollama context window is model-scoped: the probe stamps the model
  it asked about, and the window is refused for a different model — a
  per-conversation model switch could otherwise budget against a window the
  active model cannot fill (Phase 1 audit finding). Manual overrides and
  llama.cpp's server-wide `n_ctx` stay model-independent.

### Security

- Security review pass on the provider/network layer (input bounds, no
  secrets in logs) completed as part of this phase close-out: no
  high-confidence vulnerabilities; the one functional deadlock found
  (compaction could hang the composer) was fixed before release.

## [0.4.0] - 2026-12-06

### Added

- **Rules (Phase 1e)**: standing instructions now reach every model on every
  turn, from three scopes combined in order — **global** (a rules file in the
  app config dir, edited from the chat strip), **project** (`AGENTS.md` and
  `NORN.md` recognised at the opened workspace root) and **provider** (per-
  provider instructions on the provider record). Delivery is the system-
  prompt section of the provider bus: Anthropic `system` blocks (the billing
  block stays first), an OpenAI-compatible system message, Gemini
  `systemInstruction` — identical behaviour for every wire protocol.
- Rules are **always loaded** and stay out of Settings (user request
  2026-12-06): the chat strip shows a rules chip naming the active scopes,
  with a small menu for per-scope toggles, "disable all rules", and opening
  the global rules file in the built-in editor. Every source is size-capped
  (128 KiB) with an explicit truncation warning; rule files are only read
  from the configured scopes, with the `fs.rs` path-validation posture:
  symlinked rule files are refused (a cloned repo cannot point a scope at a
  file outside the workspace), and a source that cannot be read is reported
  as an error on the chip instead of being skipped silently.
- **CI pipeline** (GitHub Actions): every push to `develop`/`main` and every
  pull request runs the quality gates — `cargo fmt --check`, `clippy -D
  warnings`, `cargo test`, `cargo audit` (with the documented ignores from
  `src-tauri/audit.toml`), `svelte-check`, the frontend build and `npm audit`.
- **Branch model enforced**: `develop` is the integration branch and default
  branch; a CI job fails any pull request that does not target `develop`
  (release PRs `develop` → `main` are the only exception). Documented in the
  README and the pull request template.
- **Dependabot** (weekly): npm, cargo and GitHub Actions updates, landing as
  PRs against `develop`.

### Notes

- TypeScript stays pinned to `~6.0.3` (see 0.3.0 Notes): TypeScript 7.1 is
  expected to bring the API back and svelte-check is likely to follow, but
  there is no ETA (checked 2026-12-06). Availability is re-checked
  periodically; the pin is lifted once svelte-check supports TS 7.

## [0.3.0] - 2026-12-06

### Added

- Claude **subscription connect**: provider manager shows a "Connect
  subscription" button for Anthropic providers. It runs `claude setup-token`
  (Anthropic's supported subscription OAuth flow), captures the token inside
  Rust and stores it in the OS keyring or age vault; a "Subscription
  connected" badge comes from a new `key_present` IPC that reports secret
  presence only. The token never crosses IPC; manual token entry stays as
  fallback.
- `npm run dev:debug`: debugging is now mandatory for dev launches — WebKit
  remote inspector on 127.0.0.1:9998, `RUST_LOG=debug`, and all output teed to
  `/tmp/aistudio-dev.log` so errors stay readable after the terminal or
  session is gone (user requirement 2026-12-06).
- Chat status strip gained a **provider picker** (after the context details,
  styled as part of the strip); repoints the active conversation or the
  pre-conversation pick. "Connect subscription" is disabled once a secret
  exists (badge shows the state instead).
- **Strato icon set adopted** (user choice 2026-12-06): the app's icons now
  come from `assets/icons/strato` — activity bar, chat avatars (provider mark
  per assistant bubble), image chips and provider rows; two new icons
  (`user`, `image`) were drawn in the set's grammar. The five sample sets and
  their comparison page live in `assets/icons/` (design material belongs in
  `assets/`).
- **Per-conversation model switch**: providers can carry additional models
  (Anthropic ships the Claude family by default; existing Anthropic records
  are migrated on first start). The strip shows a second picker, and every
  assistant bubble is now stamped with the model that produced it.

### Changed

- **Renamed to Norn Studio** (user decision 2026-12-06): "AI Studio"
  collides with Google's product line. The name takes the Norns of Norse
  mythology — the weavers of fate, shaping what comes next; a studio is the
  workshop that makes. Meaning, candidate list and background live in
  `ABOUT.md`. All user-visible strings were renamed; internal identifiers
  (bundle id, keyring service prefix, localStorage keys, dev log path) stay
  on the old form on purpose so stored secrets and history survive.

### Fixed

- `static/favicon.png` still shipped the pre-prism icon artwork: the icon
  replacement commit updated the window/taskbar set (PNG/ICO/ICNS) correctly
  but wrote the old design into the web favicon; now the caret-prism sample.
- The chat top bar no longer shows an empty, unlabeled dropdown before the
  first conversation exists (it was the history switcher, misread as a broken
  provider picker): it now appears labeled once there are ≥2 conversations;
  provider selection moved to the status strip.
- **Secrets are finally persistent**: the `keyring` crate was compiled
  without backend features, so on Linux every key save landed in a
  per-process in-memory store and died with the app — the subscription
  token vanished on the next restart ("Anthropic provider requires an API
  key" on send, smoke test 2026-12-06). The Secret Service / native backends
  are now enabled (cross-platform), and backend detection probes with a real
  store-and-return round trip instead of trusting `Entry::new`. Stored
  secrets from before this fix need to be entered once more.
- **Subscription turns no longer 429**: Anthropic gates OAuth (subscription)
  `POST /v1/messages` on a billing-attribution system block — without it the
  API returns `rate_limit_error` even while quota remains (bisected
  2026-12-06; it is the only requirement, no special headers or URL flags
  needed). OAuth turns now carry an honest `x-anthropic-billing-header`
  block (`cc_entrypoint=norn`); API-key turns are unchanged.
- **The model picker lists only what the API provides**: a connection test
  (and the subscription connect) caches the backend's `/models` report on
  the provider record; Anthropic falls back to the Claude family list until
  the first test. The model typed in the provider settings is no longer
  appended to the list, so it never appears twice (user report
  2026-12-06).
- **Assistant avatars follow the answering provider**: each assistant turn
  is stamped with its provider and the Strato icon (per provider kind) is
  picked per message — switching providers mid-conversation used to repaint
  every older bubble with the newest provider's icon. The empty placeholder
  bubble also no longer shows next to the streaming bubble.

## [0.2.0] - 2026-12-06

### Added

- Anthropic provider accepts Claude **subscription** OAuth tokens: keys that
  are not `sk-ant-api…` are sent as `Authorization: Bearer`, API keys keep
  `x-api-key`.

### Changed

- Resizable sidebar: drag splitter between sidebar and main area (180–720 px,
  width persists).
- Unified control metrics: one `--control-h` token aligns buttons, selects and
  inputs; selects use `appearance: none` plus a wrapper-drawn arrow because
  WebKitGTK clips native select text at fixed heights and silently drops
  data-URI SVG backgrounds.
- Version reported by `app_info` and status bar: 0.2.0.

### Fixed

- Settings → Modules no longer lists the Settings module itself (it is always
  active).
- Collapsed select text was unreadable (clipped sliver) on WebKitGTK.
- Secret-storage status printed the raw i18n key `chat.vaultMode.*`: the Rust
  `StoreMode` serializes lowercase (`oskeyring`, `vaultfile`) while the
  locales and the frontend compared `osKeyring`/`vault_file`.

- Phase 1 chat core: provider bus in Rust (OpenAI-compatible incl. Ollama/
  llama.cpp/LM Studio, Anthropic, Gemini) with SSE streaming; streaming chat
  view with sanitized markdown (marked + DOMPurify), stop/cancel, and local
  image thumbnails opening the built-in viewer.
- Secret storage: OS keyring primary, `age`-encrypted vault fallback with
  master-password unlock (scrypt, armored file, 0600); keys never reach the
  frontend or logs.
- Provider manager: add/edit/delete providers, connection test (model list),
  per-provider key entry with vault-unlock prompt.
- Local-slot concurrency governor: at most 75% of a backend's configured
  parallel slots for our streams; status strip under the chat shows model,
  slot usage, governor cap, context-token estimate and a compaction hint.
- Conversation persistence (bounded local history) and chat entry point in
  the activity bar (chat is a main-surface module).

- Tauri 2 + SvelteKit 3 + TypeScript app shell ("AI Studio"), single-binary
  desktop app for Windows/macOS/Linux.
- Module contract v0: manifest format, registry, lazy view loading, and a
  Settings → Modules menu with activate/deactivate and schema-driven config
  forms. Built-in modules: Explorer, Chat (stub), Editor, Settings.
- App shell: activity bar, sidebar, main area, status bar; theme follows the
  system (`prefers-color-scheme`) with manual light/dark override; language
  follows the system with EN/DE override; both persisted.
- File explorer with native folder picker and lazy-loaded tree.
- CodeMirror 6 editor: tabs, syntax highlighting (TS/JS, JSON, Markdown,
  Rust, Python), dirty-state tracking, atomic save (Mod+S), theme sync.
- Rust IPC command modules (`commands/{app,fs}`): `app_info`, `list_dir`,
  `read_text_file`, `write_text_file` — path-validated, 5 MiB size caps,
  atomic temp+rename writes.
- `audit.toml` documenting allowed cargo-audit warnings with rationale and
  re-check triggers; `npm audit` clean.

### Changed

- SvelteKit upgraded 2.x → 3.5.0 (high-severity advisories in 2.x); config
  migrated from `svelte.config.js` (removed in Kit 3) into the Vite plugin;
  `tsconfig.json` extends `$app/tsconfig`; `$app/environment` → `$app/env`.

### Security

- CSP configured in `tauri.conf.json` (no wildcard origins).
- glib unsoundness RUSTSEC-2024-0429 resolved via toolchain update
  (rustup stable 1.93.1 → 1.100.1) and GTK-stack update (glib 0.22.11).

### Notes

- TypeScript deliberately pinned to `~6.0.3`: svelte-check crashes on
  TypeScript 7 (tested 2026-12-05). Unpin when svelte-check supports TS 7.

[Unreleased]: https://github.com/Test0rMaik/NornStudio/commits/main