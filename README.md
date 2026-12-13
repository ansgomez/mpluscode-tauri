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
cargo test --workspace      # Rust tests
npm --prefix app test       # frontend tests
npm --prefix app run tauri dev
```

## License

MIT, see [LICENSE](LICENSE).
