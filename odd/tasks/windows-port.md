# Windows port

Port Eco to Windows (x86_64-pc-windows-msvc) for the user's laptop (Ryzen 7 5000, Radeon Vega iGPU).
Branch `feat/windows-port` from main 674093b. Linux behavior must stay unchanged.

## Specs

- S1. Start the port now; the Vulkan benchmark comes later: «Port ya, benchmark después (Recomendado)» — «Vulkan queda como una feature opcional que se agrega cuando tengas los números de la laptop.»
- S2. Global shortcut on Windows: «Hotkey registrado por Eco (Recomendado)» — «Eco registra el atajo global (RegisterHotKey) y lo podés configurar en Ajustes. Por defecto sería Ctrl+Alt+Espacio o similar.»
- S3. Verification: «Job de Windows en CI (Recomendado)» — «Se agrega windows-latest a GitHub Actions (build, clippy y tests) en cada PR. Las pruebas reales las hacés vos en la laptop.»
- S4. Delivery: «Artefacto .zip del CI (Recomendado)» — «El CI deja eco.exe descargable. Sin instalador por ahora.»
- S5. The workspace compiles, passes clippy `-D warnings` and tests on Windows (follows from S3); Linux CI stays green and Linux behavior is unchanged.
- S6. On Windows, `eco toggle-dictado`, `eco serve` and the UI single-instance control channel work as on Linux (same `eco-ipc/1` protocol), over a per-user local named pipe instead of a Unix socket.
- S7. On Windows, Eco shows a notification-area (tray) icon with the same states and menu as the Linux indicator (Grabar/Detener, Ver transcripción, Copiar, Historial, Ajustes, Salir).
- S8. On Windows, auto-copy to the clipboard and notifications work.
- S9. README documents building, the CI artifact and the hotkey on Windows.

## Tasks

- [ ] T1 (S5, S3, S6) Compile on Windows: named-pipe IPC backend with the same API (`interprocess`, Windows-only dep) and tests; cfg-gate ksni tray and notify-rust (Linux-only deps), `install-desktop` refuses off Linux, detached spawn without `setsid` on Windows; add the Windows CI job. Route: inline. Commit: —
- [x] T2 merged into T1 (the app cannot compile on Windows without an IPC backend).
- [ ] T3 (S7) Windows tray icon reusing the pure tray logic. Route: inline. Commit: —
- [ ] T4 (S8) Clipboard (arboard) and notifications on Windows. Route: inline. Commit: —
- [ ] T5 (S2) Global hotkey registered by Eco, configurable in Ajustes, default Ctrl+Alt+Espacio. Route: inline. Commit: —
- [ ] T6 (S4) CI uploads a zip with eco.exe. Route: inline. Commit: —
- [ ] T7 (S9) README Windows section. Route: inline. Commit: —
- [ ] T8 (S1, S3) User manual test on the laptop; then Vulkan benchmark (later). Route: user. Commit: —

## Log

- L1. User (2026-12-19): «Actualmente me encuentro vía remota en mi celular, podemos comenzar lo del port de Eco para Windows?»
- L2. User answers (2026-12-19): S1-S4 options chosen as quoted above.
- L3. Explore map: gpui_platform 0.3.0 selects gpui_platform_windows automatically by target; workspace lint `unsafe_code = "forbid"` → prefer safe crates (named pipes, tray, hotkey); history `make_private` already no-op off Unix; ipc API is in `crates/ipc/src/unix.rs`.
- L4. Local evidence: `cargo check/clippy --target x86_64-pc-windows-msvc` works here for core, dsp, capture, ipc, ui; history (bundled sqlite) and transcribe (whisper.cpp) need the MSVC toolchain, so only CI proves them. cpal's `pipewire` feature is a no-op on Windows (target-gated dep). Open point: eco.exe is a console binary, so launching the window may show a console; handle in T5/T6 (the hotkey makes `toggle-dictado` unnecessary on Windows).
