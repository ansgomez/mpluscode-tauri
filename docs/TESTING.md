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
