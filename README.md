# openchat

openchat is a standalone AI chat client built with Rust, egui, and eframe. The interface follows an OpenChamber-style three-pane layout and settings design, with Tokyo Night colors. The project is designed to work with external interfaces only; it does not bundle or host model runtimes.

Integrations include OpenCode (attachment and managed server modes, with skills planned), configurable CPU governor controls, Slop Law (anti-slop prompt and linting tools), and a Telegram bot. Releases are currently planned to be unsigned.

The workspace now includes the egui desktop app, CPU governor controls, provider integrations, Slop Law tooling, OpenCode attachment and managed mode, and a Telegram bot. Remaining work is packaging and final polish.

## Workspace

- `app`: eframe desktop application shell
- `core`: configuration and tracing setup
- `providers`: provider integrations (planned)
- `opencode`: OpenCode integration (attachment and managed server modes)
- `governor`: CPU governor integration (planned)
- `slop`: Slop Law tools (planned)
- `telegram`: Telegram bot integration (planned)
- `skills`: skill frontmatter parsing and discovery

## Build

Install the stable Rust toolchain, then run `cargo run -p openchat-app`. On Linux, eframe may require the system development libraries documented by its platform dependencies (X11/Wayland and OpenGL/EGL).

## Acknowledgements

The settings and layout design is inspired by [OpenChamber](https://github.com/openchamber/openchamber) (MIT licensed); its UI patterns were used as a design reference. The Slop Law chat rules are adapted from [miqdadbadjuber/anti-slop](https://github.com/miqdadbadjuber/anti-slop) (MIT licensed).

## License

The workspace currently declares dual MIT/Apache-2.0 licensing.
