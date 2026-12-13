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
- [ ] In an HTML deck, the slide follows the sidebar selection, and selecting a slide in the deck moves the sidebar.
- [ ] Video plays in an HTML deck.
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

- [ ] The deck iframe cannot call the app. Open the devtools, pick the deck iframe as the console context (Windows: right-click the deck, Inspect; the frame shows up as `http://mpc.localhost/...`) and run:
  - `typeof window.__TAURI_INTERNALS__`. On macOS and Linux expected `"undefined"`. On Windows (WebView2) Tauri injects its scripts into subframes, so it may be `"object"`; then the next check must fail.
  - `window.__TAURI_INTERNALS__.invoke('get_settings').then(r => console.log('LEAK', r), e => console.log('refused', e))`. Expected: `refused` (or a TypeError where the object is undefined), never `LEAK`. Also try `invoke('plugin:clipboard-manager|write_text', {text: 'x'})`: refused, and the clipboard is unchanged.
  - `origin`. Expected: `"null"` (the iframe sandbox has no `allow-same-origin`).
  - `fetch('ipc://localhost/get_settings')` (Windows: `http://ipc.localhost/get_settings`) fails (blocked by the deck's CSP).
- [ ] The deck cannot send data out: in the deck iframe's console, `fetch('https://example.com')` and `new Image().src` with an `http:` URL are blocked (CSP errors in the console); `navigator.sendBeacon('https://example.com', 'x')` returns false or is blocked.
- [ ] With the opaque deck origin, a Marp deck still works: its fonts load (no CORS errors in the console), images and videos show, and the slide follows the sidebar and moves it back (postMessage).
- [ ] A deck link with `target="_top"` (add `<a href="https://example.com" target="_top">x</a>` to a test deck, rebuild, click it) does not replace the app: the app stays, and the link opens in the system browser or nothing happens.
- [ ] The hook port refuses requests without the token: while the agent runs, read the port from `MPLUSCODE_HOOK_ADDR` in the agent's environment, then send `printf 'wrong\n{"event":"Stop","payload":{}}\n' | nc 127.0.0.1 <port>`. The connection closes without a reply and no turn ends in the app.
- [ ] The app page has a Content Security Policy: in the devtools of the main window, no CSP violations appear while opening a course, viewing a PDF and an HTML deck, and using the terminal.
