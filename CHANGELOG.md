# Changelog

Each release's notes on GitHub come from its section here (`## X.Y.Z`).

## 0.3.33

- OpenCleaner’s macOS confirmations now match the current page’s theme, regardless of the system appearance. Text and controls remain readable in Project Junk, System Junk, Space Lens, Process Doctor, and other in-app dialogs.
- Final removal confirmations are compact and summarize the selected items without repeating file paths. Cancel is still available and the existing selection and deletion checks remain in place.

## 0.3.32

- On macOS, the Dashboard’s Review dialog now uses readable system text and control colors. The Process Doctor title, app name and buttons no longer disappear against the light sheet.

## 0.3.31

- On macOS, review a busy app from the Dashboard's CPU or Memory page. Process Doctor shows the matching app and its processes, distinguishes recent CPU activity from memory use, and explains why it recommends waiting or reviewing an app. Quitting remains an explicit choice, with protected processes excluded and process identity rechecked before acting.
- On macOS, the storage goal field and focused controls are easier to read. Dashboard cards adapt to the window width, and both the Dashboard and menu bar distinguish current readings from loading, stale or unavailable data.
- System Junk and file review make the current filter and selected items outside it explicit before cleanup. The app shows what is included before you confirm. Improved keyboard and VoiceOver interaction for checkboxes, folder rows and previews.
- Clearer macOS permission guidance, update-check outcomes and History restore results.
- On Windows, OpenCleaner follows system Contrast Themes and exposes names, roles, focus and selection for the painted controls through UI Automation. Native CI now checks keyboard navigation and exercises the UI Automation provider.

## 0.3.30

- macOS Space Lens now separates items ready for Trash from blocked items before you confirm. It shows the reason for each blocked item, offers the relevant macOS permission settings when identifiable, and rechecks the file identity before moving it. Full Disk Access is no longer presented as a fix for every failure.
- The macOS Dashboard can look for rebuildable caches toward a storage goal. You choose when to scan, review the estimated space and select what to clean. The shortlist skips personal files, simulator devices and project checkouts.
- After moving files to Trash, Undo restores only items from that operation. History can put back a batch, and neither route overwrites an existing file. Moving files to Trash is no longer reported as space already freed.
- Space Lens, measurements and the read-only MCP server now honor updated exclusions across processes. Duplicate scans respond to cancellation; exclusion checks, batch restores and waiting for developer-tool commands do less repeated work.
- Docker cleanup checks the local engine and selected object before acting. The macOS installer verifies the official signing identity before replacing files. Windows updates stage the replacement first, and Startup Items records recovery information before changing the registry.
- Windows Space Lens renders only the rows in view. Native Windows smoke tests now verify navigation in both English and Vietnamese.

## 0.3.29

- Dashboard: the detail pages have the same Back button as Space Lens (and ⌘[) and show the card's headline under the title. Charts have a readable legend and axis labels, the four cards and the CPU/Memory detail cards share one height, and Top processes became Top apps (Chrome's helpers add up, long names no longer cut off).
- The window opens taller (up to 1000 pt, never more than 92 % of the screen) so the whole Dashboard shows without scrolling. The saved window size is reset once to apply it.

## 0.3.28

- Dashboard: the CPU, Memory, Disk and Trash cards open a detail page, and the CPU, Memory and Disk cards show a short history chart.
- CPU details: usage per core (performance and efficiency cores on Apple silicon), user/system/idle split, load average, GPU use and thermal state.
- Memory details: app, wired, compressed and cached memory, swap used, swap and page rates, compression ratio, memory pressure and the apps using the most memory.
- Disk details: purgeable space, read/write speed, SMART status and the number of local Time Machine snapshots, with notes on what OpenCleaner can and cannot do about them. Network speed and totals (all active interfaces added together, so a VPN can count traffic twice) and battery health on laptops.
- Fixed a crash on Macs without per-core CPU type information (virtual machines): the Dashboard reading released a null Core Foundation object. Dashboard readings no longer wait on `tmutil`/`diskutil`, and "Top apps by CPU" now lists the busiest apps rather than the biggest in memory.
- A health line under the title (Good, Needs attention, Critical) and new suggestions when memory is under pressure or swap is nearly full.

## 0.3.25

- `oce mcp`: paths starting with `~` (`~`, `~/Library`) now mean the home folder in every tool. Before, `space_lens` and `measure_paths` answered "No such file or directory" for them.

## 0.3.24

- `oce mcp`: the system junk scan no longer hands the agent its plan id (the other tools already held it back). No tool could use it, but it contradicted the read-only promise: nothing an agent receives can be used to remove anything.
- `oce mcp`: `space_lens` answers are much shorter. Empty folders are left out and only the 40 biggest entries are listed (`top` and `min_mib` change that); `omitted` says how many entries and bytes were left out.

## 0.3.23

- New: `oce mcp`, a read-only server for AI agents (Model Context Protocol). An agent can look at your disk (Space Lens, large old files, project junk, installers, duplicates, developer tools, processes…) and propose what could go, with reasons and a confidence for each. No tool removes or changes anything: acting on a proposal stays with you, in the app.
- `oce mcp install` sets it up in the agents found on the machine (Claude Code, Codex, Gemini CLI, Claude Desktop) and `oce mcp uninstall` takes it out. Releases now include `oce` for macOS (`oce-macos`, universal) and Windows (`oce-windows.exe`). On macOS one line does it all: `curl -fsSL https://raw.githubusercontent.com/BuiHung1612/OpenCleaner/main/install.sh | sh -s -- --mcp-only`.

## 0.3.22

- Space Lens shows results sooner: `node_modules` and `target` folders (often most of the files in a developer's folder) are measured last, in the background, so the other folders finish first and the rest fills in as they complete. The scan takes as long as before, and the sizes are the same.

## 0.3.21

- Fixes the Windows build of 0.3.20 (no other change).

## 0.3.20

- macOS: the Full Disk Access check works on current macOS (it looked for a file newer systems no longer have, so it always said "Not allowed"). With access granted, Space Lens no longer offers "Grant Access…" and says some system folders are off limits (they need administrator rights).
- macOS Space Lens: an offline cloud folder (Google Drive, iCloud…) no longer marks Home as partly measured.
- Space Lens uses much less memory when you open folder after folder: the directory cache is kept and updated between scans (and let go after 90 seconds idle) instead of being read again each time, rows and the cache file are smaller (the file is about half the size). The first scan after updating is a full one.

## 0.3.19

- Fixes the Windows test that blocked 0.3.18: repeat scans now see a file that grew in place through the NTFS journal.
- Windows: a folder the journal calls unchanged is trusted for 1 hour instead of 6 (NTFS posts the changes of open files only when they close).
- macOS: the "do not download cloud files" scan policy no longer sticks to the thread that asks for a single stat.
- macOS Space Lens: "smaller files" keeps the "can't read" flag, and the Time Machine snapshot count can no longer stall on long output.

## 0.3.18

- macOS: buttons, switches and the search field now react to a click anywhere on them, not only on their icon or text. The tick circles in Space Lens and the small chevron and minus buttons have a larger target.
- macOS Space Lens: the startup disk's "System & other" row is broken down. System, Private data, Optional software and Unix tools are named rows (not selectable), "Purgeable" shows the space macOS gives back when it needs room (with the number of local Time Machine snapshots), and a folder that could not be read says so, with a button to open Full Disk Access.
- Space Lens: a folder with hundreds of files lists its folders and its 300 biggest files, and the rest as one "smaller files" row with their total size and count. Folders a tool regenerates (`node_modules` beside a `package.json`, `target` beside a `Cargo.toml`, caches tagged by Cargo or Swift Package Manager…) are marked "Safe to clean".
- Scans use one thread per core from 8 cores up (about 9% faster than before in a measured run, with the responsiveness of the machine unchanged), skip empty folders on APFS, and no longer download cloud files that are not on the Mac: those folders show as partly measured.
- macOS: System Junk filters and sorts its lists once instead of on every redraw.
- Windows (experimental, untested on real drives): repeat Space Lens scans use the NTFS change journal, readable without administrator rights, to reread only the folders that changed.

## 0.3.17

- macOS: icons load off the main thread, so rows and bubbles no longer freeze Back and other buttons while a scan hammers the disk. Space Lens redraws live results at most four times a second, and its bubbles move instead of replaying their entrance when sizes reorder.
- macOS: scan workers run at user-initiated priority (about 14% faster in a measured run, and no longer starved by other apps); the window stays above them. Progress snapshots build only the largest 200 rows, and hard-link bookkeeping no longer shares one lock.
- macOS: System Junk reads each rule's items once per scan instead of on every redraw, and review lists build only the visible rows. Folder checks and size formatters are reused instead of redone per row.
- Windows (experimental, untested on real drives): when OpenCleaner runs as administrator, scanning a whole NTFS drive reads the drive's file table instead of every folder. Without administrator rights, or on other file systems, scans work as before.

## 0.3.16

- macOS: Back and Scan Again in Space Lens no longer freeze while a scan runs. Scan progress is coalesced to the latest update, Space Lens rows and bubbles are parsed once off the main thread, and only the largest rows are drawn while a scan is still measuring.
- Scans keep one or two cores free and run helper threads at utility priority unless Fast scans is on; progress updates carry only the largest entries, and the final result is still complete.
- Rapid repeated presses of Back, Scan Again and Start Over are coalesced. Result caches are written without a second serialization, and large old caches are not drawn as a preview.
- System Junk and file review scans keep only the newest progress update; the Picks app list is sorted once per change. Blocking engine calls run off the main thread, and Space Lens loads emit signposts for Instruments.

## 0.3.15

- macOS: System Junk and file review lists now use one compact group-filter dropdown instead of horizontally scrolling chips. The button shows the current group; open it to choose a group or return to All groups.
- Each menu entry includes its item count and size, with localized labels and accessibility text. Long selected names stay within the filter button instead of overlapping Select All.
- Group filtering is also available for review lists with more than 20 groups, including large duplicate-file lists.
- Administrator processes and moves to the Trash wait on Dispatch queues, keeping blocking I/O out of Swift's cooperative task pool when several operations run together.
- Validation: UI responsiveness tests use a process handshake rather than a wall-clock speed threshold, and hard-link fixtures flush their data before checking APFS private allocation.

## 0.3.12

**macOS**

- Section chips stay inside their horizontal scroll area instead of overlapping Select All or the sidebar.
- Dashboard updates live metrics independently of the Trash measurement, so a large Trash no longer keeps Refresh disabled. Returning to the Dashboard takes a fresh reading.
- Space Lens and Dashboard use the same immediately available disk capacity. Space Lens refreshes capacity on entry, focus and rescan, and rechecks cached folder listings while showing the previous result as old.
- Space Lens scans only the drive or folder you open, cancels scans when you leave, and prevents an older scan from replacing newer results. Cache reads and writes and moves to the Trash run off the UI thread; moving multiple items shows progress and keeps individual failures visible.
- Optimization explains each task's benefit and trade-off and leaves every task unselected until you choose it. Administrator commands no longer block the UI, and each task reports its own result and error instead of a later success hiding an earlier failure.
- Developer Tools explains why an image or runtime is considered unused and warns that older NDKs may still be pinned by projects. Last-use dates are shown as not recorded when the scan has no reliable usage history.

**Release checks**

- Publishing now waits for the engine checks as well as both application builds.

## 0.3.11

- macOS: new Process Doctor (Speed) shows which of your processes are stuck in a loop, using a lot of memory or left running, and which apps hold the most memory. Each can be quit: the app is asked to quit first, as closing it would, and Force Quit is offered only if it does not. Only your own processes are listed; system processes, Finder, Dock and the app's own parents are never offered.
- Command line: `oce hogs [--json]` lists them and `oce quit [--force] PID` quits one, with the same checks (a reused pid is refused). The engine reads processes on Windows too; the Windows page is not built yet.

## 0.3.10

- macOS: an app counts as open only while its own executable runs. Tools inside an app no longer keep its junk from being cleaned (sourcekit-lsp and DeviceHub inside Xcode.app kept DerivedData skipped while Xcode was closed).
- System Junk measures what running apps hold too, and each such row has Quit [app]: the app is asked to quit (it can still save), then the scan runs again and the row can be cleaned. What running apps hold is not counted in the total.

- Long review lists (Hidden Items, Installers, Project Junk, Large & Old Files, System Junk) have a chip per section, with its count and size, to show one section at a time instead of scrolling to it (Windows: the pick lists).
- Select All / Deselect All for the rows shown. When some of them were left unticked on purpose, a warning says what they may hold before they are ticked.

## 0.3.9

- Hidden Items gives each item a verdict: Safe to remove, Probably outdated, Still needed or Not recognized, with what it holds (a cache downloaded again when needed, the tool itself, or settings and data), whether its app is still installed, and when anything inside it was last used (the whole folder, not only its top level).
- Hidden Items looks inside tools' folders for older versions kept next to the newer one: Gradle distributions and caches, Node.js (nvm), Ruby (rbenv), Python (pyenv), Rust toolchains, Kotlin/Native, extensions of VS Code, Cursor, Windsurf, Kiro, Trae and Antigravity, and Flutter packages in .pub-cache. The newest and the one set as default stay; older downloads installed 90 days ago or more are ticked (older Node, Ruby and Python versions are only listed: projects and venvs may use them).
- Windows: text made of parts ("… · last used 3 days ago") is translated part by part.

## 0.3.8

- macOS: installing an update shows its download in a small window with a progress bar and Cancel, then "Checking and installing…", as on Windows.
- Hidden Items (macOS and Windows): the hidden folders and files in your home folder, each with what it belongs to. Old backups (`.zshrc.backup.…`) and files zsh rebuilds are ticked; download caches of tools that are no longer installed are ticked once unchanged for 90 days; the rest is only shown: in use, left by removed apps, unchanged for 6 months or not recognized. Known settings, keys and history are never listed. Everything goes to the Trash.
- Windows: a Microsoft Store package (MSIX) is built with each release; the Store copy is updated by the Store.

## 0.3.7

- Windows in Vietnamese: follows the Windows display language, or Settings › General › Language (System, English, Tiếng Việt). It uses the Mac app's translations plus the Windows-only text.
- Windows: Developer Tools page (Docker, and Android system images and older NDKs through sdkmanager).
- Windows: Settings › Cleaning › Project folders, so Project Junk also looks on other drives (D:\ and others).
- Windows: alerts in Settings › Automation when the system drive is almost full, or the Recycle Bin or Downloads grows past a size; at most once a day each.
- Dashboard (macOS): the Trash is measured again only when it changed.
- macOS: a welcome on first launch with the permissions OpenCleaner may need and the menu bar option.
- Uninstaller: an open app has a Quit button right in its row, and sizes are what removing frees (apps that share files, like ChatGPT and Codex, are no longer counted twice).
- Slim Apps remembers apps whose signature would break and leaves them unticked, saying why, until they update.
- Dashboard: shows what you freed this month (opens History), and "Empty the Trash" opens System Junk on the Trash alone.
- Touch ID for sudo: no empty button bar on Macs that cannot use it.
- Developer Tools shows how much the last System Junk scan found in developer caches; one click opens System Junk limited to that group (scanning first if needed), and Clean then acts only on what is shown.
- History: open a session to see what was skipped or could not be removed, and why (an app that was running, one that needs administrator rights…).
- System Junk removes caches that keep read-only folders (dotslash, Go modules) instead of failing on them every time.
- Developer Tools: Android emulator system images no emulator uses, and NDKs older than the newest one, removed with Android's own sdkmanager. Never ticked for you.

## 0.3.6

- System Junk › Developer tools covers editors and AI coding apps: VS Code (and Insiders), Cursor, Windsurf, Antigravity, Kiro, Trae, Qoder, Void, VSCodium, Positron, CodeBuddy, Zed, ChatGPT and Codex (including downloaded update packages), the Codex CLI cache, Claude, Orca, Factory, Superset, Sculptor, Replit, LM Studio, Jan and Msty, and JetBrains IDE and Android Studio indexes and logs. Each app has its own row and is skipped while it runs; projects, chats, models and settings are never touched. Windows gets the editors too.
- Developer Tools points to those caches in System Junk.
- macOS: the Dashboard's Trash figure is what emptying it frees, as System Junk counts it. App copies that share their space with the apps in Applications no longer show as gigabytes to free.
- macOS: lists use more of the window: pages start right under the title bar, and the Uninstaller's app list runs to the bottom until you pick an app.
- macOS: scroll bars in every list stay off the panel's rounded corners.
- macOS: Installers counts what removing a file frees: a cloned copy of an installer no longer shows its full size.
- macOS: the Dashboard's "Clean … of junk" suggestion shows what System Junk removes by default, not everything it found (Trash and privacy items are never ticked for you).

## 0.3.5

- macOS and Windows: the window opens at a more compact 1280 x 880 (the whole sidebar still fits) instead of most of the screen.
- macOS: Settings > Permissions offers "Reopen OpenCleaner" while Full Disk Access shows Not allowed: macOS applies that permission only when the app starts again.

## 0.3.4

**Windows**
- Project Junk, Large & Old Files, Installers and Duplicates now find files in folders synced by OneDrive (Desktop, Documents, Pictures…). Files that are only in the cloud are left out: removing them frees nothing on this PC.
- Project Junk looks through your whole user folder (except AppData).
- Updates install themselves: OpenCleaner downloads the new version with a progress bar you can cancel, checks it against the release's SHA-256, swaps it in and restarts. Works from 0.3.4 on, so the step from 0.3.3 is still by hand.
- Smoother page switching (no more flicker).
- The Mac illustrations on Dashboard, empty lists, the Privacy group, Space Lens and Settings > Automation.
- The window opens at most of the screen.

**macOS**
- Space Lens no longer lists mounted disk images (.dmg) as disks.
- Settings: switches and menus in the app's own style instead of the system blue.
- New colors for History (plum) and Settings (deep teal); the sidebar scroller stays off the panel's corners.
- The window opens at most of the screen, so the whole sidebar fits on large displays.

## 0.3.3

- Windows: Desktop, Documents and the other user folders are found where Windows really keeps them; Project Junk also looks in Android Studio, Flutter and Visual Studio project folders.
- Windows: quicker page fade, an icon on every Space Lens bubble, stronger colors in the light theme.
- macOS: Settings sections line up with the tabs.

## 0.3.2

- macOS: Settings is a page of the main window with tabs (⌘, opens it), no separate window.
- Windows: Settings in tabs like macOS (updates, excluded folders, Large & Old Files limits, dashboard refresh).
- Windows: motion like the Mac (page fade, growing meters, Space Lens bubbles that spring in), off when Windows' animation effects are off.
