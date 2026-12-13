# M+Code

A cross-platform desktop app for working on [Marp](https://marp.app) slide decks, course folders and PDF projects together with a coding agent. It shows a project sidebar, a PDF/HTML viewer and an embedded agent terminal; after each agent turn the deck is rebuilt and the viewer reloads. Built with Tauri 2, Rust, React and TypeScript.

This is an unofficial project. It is not made by, affiliated with or endorsed by the Marp team. It is the cross-platform sister of a macOS-only Swift app.

## Prerequisites

- An agent CLI on your PATH (default command: `claude --permission-mode auto`).
- Windows: use WSL. The agent and the build tools must be installed inside WSL; the app runs every command through `wsl.exe`.
- Node.js and Chromium are needed to build plain Marp decks.
- To build the app: Rust (stable), Node.js with npm, and on Linux the WebKitGTK packages (`libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev patchelf`).

## Development

```sh
npm --prefix app install
npm --prefix app run build  # must run before cargo test: generate_context! needs app/dist
scripts/prepare-sidecar.sh  # builds the hook helper the app bundles (externalBin)
cargo test --workspace      # Rust tests
npm --prefix app test       # frontend tests
npm --prefix app run tauri dev
```

Run `scripts/prepare-sidecar.sh` again after changing `hook/` or the hook protocol (`core/src/hooks.rs`). Tauri copies the prepared helper over `target/debug/mpluscode-hook`, so a stale one also makes the helper tests run the old binary.

## Notes

- HTML decks run in a separate deck view (their own webview, laid over the viewer) with no access to the app (no app commands, no plugins). A deck may load its own files and remote images, but cannot fetch data or post forms, and only the course's HTML pages may be shown there; links open in the system browser. Forms and Marp's presenter view (a second window) do not work inside the app. Open the built HTML in a browser for those.
- Windows: Claude's hooks reach the app from inside WSL over the network. With the default WSL2 NAT networking the app listens on the `vEthernet (WSL…)` adapter as well as on `127.0.0.1`; it starts WSL before the agent and checks the adapter's address at every agent start. Windows Firewall may ask to allow this listener. If hooks still do not arrive (the app shows "Claude's hooks did not answer"), turn on mirrored networking, where WSL reaches the app on `127.0.0.1` directly: add `networkingMode=mirrored` under `[wsl2]` in `%UserProfile%\.wslconfig`, then run `wsl --shutdown`.

## Releases

Pushing a tag `v*` runs `.github/workflows/release.yml`, which builds Windows (NSIS), Linux (AppImage, deb) and macOS (app) bundles and creates a draft GitHub release. The Windows installer also ships a static Linux build of the hook helper (`resources/linux/mpluscode-hook`), built in a separate Linux job, because the agent runs inside WSL. To build locally: `scripts/prepare-sidecar.sh` (`.ps1` on Windows), then `npm --prefix app run tauri build`.

## License

MIT, see [LICENSE](LICENSE).
