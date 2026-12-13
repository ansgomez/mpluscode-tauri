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

## Notes

- The HTML viewer is sandboxed, so Marp presenter view, alerts and forms do not work inside the app. Open the built HTML in a browser for those.

## Releases

Pushing a tag `v*` runs `.github/workflows/release.yml`, which builds Windows (NSIS), Linux (AppImage, deb) and macOS (app) bundles and creates a draft GitHub release. The Windows installer also ships a static Linux build of the hook helper (`resources/linux/mpluscode-hook`), built in a separate Linux job, because the agent runs inside WSL. To build locally: `scripts/prepare-sidecar.sh` (`.ps1` on Windows), then `npm --prefix app run tauri build`.

## License

MIT, see [LICENSE](LICENSE).
