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

- [ ] T1 (S5, S3, S6) Compile on Windows: named-pipe IPC backend with the same API (`interprocess`, Windows-only dep) and tests; cfg-gate ksni tray and notify-rust (Linux-only deps), `install-desktop` refuses off Linux, detached spawn without `setsid` on Windows; add the Windows CI job. Route: inline. Commit: 8de8d3c (deps+lock), f336466. Local: Windows clippy (ui, ipc, core, capture, dsp) and Linux fmt/clippy/tests green; CI run 50506597699 pending.
- [x] T2 merged into T1 (the app cannot compile on Windows without an IPC backend).
- [ ] T3 (S7) Windows tray icon reusing the pure tray logic. Route: worker (context backstop). Commit: 0e42a50 (tray-icon dep+lock), 73fe797. Local: eco-ui 121 tests, Windows clippy eco-ui, Linux workspace clippy/tests/fmt green; CI run 50507232000 pending; real behavior needs the laptop (T8). Left click opens the window (Windows convention); right click opens the menu.
- [ ] T4 (S8) Clipboard (arboard) and notifications on Windows. Route: inline. Commit: 59dbdde. Local: Windows clippy eco-ui, eco-ui 121 tests, fmt green; toasts have no action callback on Windows (announce only); real behavior pending T8.
- [ ] T5 (S2) Global hotkey registered by Eco, configurable in Ajustes, default Ctrl+Alt+Espacio. Route: worker (context backstop). Commit: de0baa5 (dep+lock), 00298cc. Local: eco-core 68+9+10, eco-ui 135, eco 57 tests, Windows clippy ui+core, Linux workspace green; runtime pending T8.
- [ ] T6 (S4) CI uploads a zip with eco.exe. Route: inline. Commit: 3d3158c (job `windows-package` on push to main / workflow_dispatch; zip has eco.exe, eco-gui.exe, README, licenses; new bin `eco-gui` = window under the Windows GUI subsystem, logs to serve.log). Pending: first packaged run.
- [ ] T7 (S9) README Windows section. Route: inline. Commit: —
- [x] T9 (S4) Windows data in %LOCALAPPDATA% (non-roaming) instead of %APPDATA%; Linux unchanged (directories gives the same XDG dir). Route: inline. Commit: see git log "fix(core): keep Eco data".
- [ ] T8 (S1, S3) User manual test on the laptop; then Vulkan benchmark (later). Route: user. Commit: —

## Manual tests on the laptop (T8, next session)

The user has no access to the laptop in this session (L9); everything below waits for it.

1. Download `eco-windows-x86_64.zip` from the latest CI run (job «Windows package (eco.zip)»), unzip to `%LOCALAPPDATA%\Programs\Eco`, run `eco.exe models download`.
2. Open `eco-gui.exe` by double click: the window opens with no console window; SmartScreen warning is expected once.
3. Notification-area icon: gray at rest; right click shows Grabar, Ver transcripción, Copiar, Historial, Ajustes, Salir; left click opens the window.
4. Hotkey Ctrl+Alt+Espacio starts recording (icon red), again stops it (animation, then green check ~3 s, then gray); text appears in Historial.
5. Auto-copy: paste in Notepad after a dictation; a toast «Transcripción lista» appears (no Copiar button on Windows).
6. Ajustes → «Atajo global»: switch to Ctrl+Shift+Espacio, it works immediately and survives a restart; pick a combination another app owns (if any) → notice and the previous one keeps working.
7. `eco.exe toggle-dictado` from PowerShell with the window open toggles recording; with Eco closed it starts the window without a console.
8. Second `eco-gui.exe` while one runs: refused (single instance); the log `%LOCALAPPDATA%\eco\data\serve.log` explains it.
9. «Salir» from the icon menu removes the icon and ends the process.
10. Benchmark (S1, later): CPU transcription time for a ~10 s dictation with large-v3-turbo, to decide on a Vulkan feature.

## Log

- L1. User (2026-12-19): «Actualmente me encuentro vía remota en mi celular, podemos comenzar lo del port de Eco para Windows?»
- L2. User answers (2026-12-19): S1-S4 options chosen as quoted above.
- L3. Explore map: gpui_platform 0.3.0 selects gpui_platform_windows automatically by target; workspace lint `unsafe_code = "forbid"` → prefer safe crates (named pipes, tray, hotkey); history `make_private` already no-op off Unix; ipc API is in `crates/ipc/src/unix.rs`.
- L9. User (2026-12-19): «Recuerda que no tengo la laptop ahora mismo, si hay que verificar algo que sea en otra sesión, podemos acumular solo lo necesario para probar y hacerlo después.»
- L8. T5 design (worker): `Settings::hotkey` (default "ctrl+alt+space", serde default), `crates/ui/src/hotkey.rs` pure parse/presets (Ctrl+Alt+Espacio, Ctrl+Shift+Espacio, Ctrl+Alt+D, Win+Alt+Espacio), `hotkey/windows.rs` with `global-hotkey` 0.9 on the GPUI main thread; parent chose `DriverCommand::SetHotkey(String)` to persist the Ajustes choice (single settings path), reverting a combination Windows refuses.
- L7. Slice boundary: T4 (59dbdde) + T6 (3d3158c) form the third slice (~120 lines).
- L6. Slice boundary: T3 (0e42a50, 73fe797, ~560 authored lines) is the second review slice.
- L5. Slice boundary: T1 is the first review slice (~591 authored lines incl. the new `crates/ipc/src/windows.rs`); later tasks start a new slice.
- L4. Local evidence: `cargo check/clippy --target x86_64-pc-windows-msvc` works here for core, dsp, capture, ipc, ui; history (bundled sqlite) and transcribe (whisper.cpp) need the MSVC toolchain, so only CI proves them. cpal's `pipewire` feature is a no-op on Windows (target-gated dep). Open point: eco.exe is a console binary, so launching the window may show a console; handle in T5/T6 (the hotkey makes `toggle-dictado` unnecessary on Windows).
