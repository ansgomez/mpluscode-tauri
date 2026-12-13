# Manual test checklist

Run this on a fresh install of a release build. Automated tests cover the logic; these checks need a human.

## Setup

- [ ] Windows only: WSL is installed with `claude` and Node.js plus Chromium available inside it.
- [ ] Linux/macOS: `claude`, Node.js and Chromium are on your PATH.
- [ ] The app starts and shows the new icon.

## Projects

- [ ] Open a Marp course folder on a normal disk (Windows: a folder on `C:`). The sidebar lists the decks.
- [ ] Windows only: open a folder inside the WSL filesystem (`\\wsl.localhost\<distro>\...`). It works the same.
- [ ] Open a single deck and open a PDF project.

## Viewer

- [ ] The PDF loads in the viewer.
- [ ] An HTML deck loads with its fonts.
- [ ] In an HTML deck, the slide follows the sidebar selection, and selecting a slide in the deck moves the sidebar (the deck reports its slide through the `/__mpc/slide` beacon; no requests to it fail in the deck's network tab).
- [ ] Video plays in an HTML deck. Switching to PDF or to another deck stops it (the deck view is unloaded).
- [ ] The HTML deck view (its own webview, laid over the viewer) sits exactly on the viewer area, with no gap or overlap at the edges:
  - after resizing the window (wider, narrower, taller, maximised, and back);
  - while and after dragging both splitters, and when the build log or a notice opens or closes;
  - after switching PDF → HTML → PDF → HTML, and between decks (in PDF mode no deck view is left on top of the PDF);
  - with the window on a second screen with another scale factor (Windows and Linux: 100 % and 150 %).
- [ ] Opening Settings or the Recent menu hides the HTML deck view (the dialog and the menu are fully visible and usable); closing them shows it again at the same place.
- [ ] Opening a folder without decks, or closing the deck, leaves no deck view behind.
- [ ] Reloading the main page while an HTML deck is shown (Windows: F5 in the app; elsewhere: right-click, Reload in the main page's devtools) leaves no deck view over the reloaded app; switching to HTML again shows it in the right place. Do it once right after opening the first HTML deck of a run too: the app must not hang.
- [ ] A PDF project reloads after the PDF is rewritten, and keeps the page.

## Agent

- [ ] The terminal is sized correctly (resize the window, text reflows) and `claude` starts.
- [ ] The context line (current deck and slide) appears in Claude's prompt context.
- [ ] At the end of an agent turn the deck rebuilds and the viewer jumps to the changed slide.
- [ ] Hooks unreachable: block the helper (rename it) and start the agent. The app shows the hooks-unreachable fallback message and turns still end.
- [ ] Windows only: killing the agent (close the session) ends the `claude` process inside WSL (check with `ps` in WSL).
- [ ] Windows only, default NAT networking: cold boot, open M+Code first (WSL not yet running), open a course. The context line arrives with the first prompt, without restarting the app.
- [ ] Windows only: after `wsl --shutdown` while the app runs, restart the agent. The context line arrives again.
- [ ] Windows only, mirrored networking (`networkingMode=mirrored`): the context line arrives.
- [ ] Windows only: a folder in a non-default distro (`\\wsl.localhost\<other distro>\...`, distro setting empty): the agent and the builds run in that distro.
- [ ] A missing tool: with `make` or `claude` missing (inside WSL on Windows), the build status line says "command not found"; without Chromium/Chrome a plain Marp PDF build says so.

## Builds

- [ ] A deck folder named `a $HOME b` builds (Windows: inside WSL too), and the output lands in that folder.
- [ ] A deck file named `slides.MD` (upper case) builds on Linux and inside WSL.
- [ ] Cancel stops the whole build. Set a deck's PDF build command to `trap '' TERM; sleep 300`, start a build, then open another course (or quit the app). Within about 3 s no `sleep 300` is left (`ps -ef | grep 'sleep 300'`; on Windows run it inside WSL: the build runs there in its own process group, with its group id in `/tmp/mpluscode-build-*.pid`, and cancel runs `kill -TERM`, then `kill -KILL` after 2 s, on that group). Quitting never hangs longer than about 3 s.
- [ ] An automatic build whose output was rebuilt meanwhile (for example from a terminal) is skipped with "up to date"; Rebuild always builds.

## Security checks before going public

Do these on Windows (WebView2), Linux (WebKitGTK) and macOS (WebKit).

- [ ] The deck view cannot call the app. HTML decks run in their own webview (label `deck`), which has no capability; the app refuses its commands by webview label. Open the devtools of the deck view (right-click the deck, Inspect; its URL is `mpc://localhost/...`, on Windows `http://mpc.localhost/...`) and run:
  - `typeof window.__TAURI_INTERNALS__`. It is `"undefined"`, or `"object"` (Tauri injects its IPC script into every webview); then the next checks must fail.
  - `window.__TAURI_INTERNALS__.invoke('get_settings').then(r => console.log('LEAK', r), e => console.log('refused', e))`. Expected: `refused`, never `LEAK`. The app's log (terminal of `tauri dev`) says `refused command get_settings from the "deck" webview`.
  - The same with `invoke('get_settings', {}, {headers: {Origin: 'http://tauri.localhost'}})`: still refused (headers do not matter).
  - `invoke('plugin:event|listen', {event: 'agent-output', target: {kind: 'Any'}, handler: 1})` and `invoke('plugin:dialog|open', {options: {}})`: refused (not allowed by any capability).
  - `invoke('plugin:clipboard-manager|write_text', {text: 'x'})`: refused, and the clipboard is unchanged. The main page cannot either: no webview has a clipboard permission (Copy context writes the clipboard from the backend).
  - `fetch('ipc://localhost/get_settings')` (Windows: `http://ipc.localhost/get_settings`) fails (blocked by the deck's CSP).
- [ ] The deck cannot send data out: in the deck view's console, `fetch('https://example.com')`, `fetch('/AGENTS.md')` and `new Image().src` with an `http:` URL are blocked (CSP errors in the console); `navigator.sendBeacon('https://example.com', 'x')` returns false or is blocked. `fetch('/__mpc/slide?n=%232')` is allowed (204) and moves the sidebar to slide 2.
- [ ] No workers in the deck (Windows matters most: WebView2 allows service workers on `http://mpc.localhost`). In the deck console, `navigator.serviceWorker?.register('/some/file.js')` (any `.js` of the course) is rejected (CSP `worker-src 'none'`; the app also answers 403 to service-worker script requests), and `new Worker('/some/file.js')` throws. In the devtools Application tab, no service worker is listed for the deck's origin.
- [ ] A Marp deck still works in the deck view: its fonts load, images and videos show, and the slide follows the sidebar and moves it back.
- [ ] Deck links stay out of the app: add `<a href="https://example.com">a</a>`, `<a href="https://example.com" target="_blank">b</a>` and `<a href="file:///etc/hosts">c</a>` to a test deck, rebuild, click each. `a` and `b` open in the system browser and the deck stays; `c` does nothing. In the deck console, `location = 'tauri://localhost/'` (Windows: `'http://tauri.localhost/'`) is blocked and the deck stays.
- [ ] The hook port refuses requests without the token: while the agent runs, read the port from `MPLUSCODE_HOOK_ADDR` in the agent's environment, then send `printf 'wrong\n{"event":"Stop","payload":{}}\n' | nc 127.0.0.1 <port>`. The connection closes without a reply and no turn ends in the app.
- [ ] The app page has a Content Security Policy (with `frame-src 'none'`: it embeds no frames): in the devtools of the main window, no CSP violations appear while opening a course, viewing a PDF and an HTML deck, and using the terminal.
