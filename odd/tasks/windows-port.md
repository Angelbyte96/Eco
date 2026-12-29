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
- S10. Second launch: «Mostrar la ventana existente (Recomendado)» — «Agrega un comando `show` al protocolo IPC. El segundo arranque le pide a la instancia que muestre su ventana y se cierra. En Linux funcionaría igual desde el lanzador.»
- S12. Vulkan: «me parece bien que solo la versión de Windows sea la que se quede con el Vulcans en el paquete»; Ubuntu packages stay without it.
- S11. Start with Windows: «Sí, interruptor en Ajustes (Recomendado)» — «Agrega o quita una entrada en HKCU\...\Run que apunta a eco-gui.exe, arrancando oculto en la bandeja. Solo en Windows.»

## Tasks

- [x] T1 (S5, S3, S6) Compile on Windows: named-pipe IPC backend with the same API (`interprocess`, Windows-only dep) and tests; cfg-gate ksni tray and notify-rust (Linux-only deps), `install-desktop` refuses off Linux, detached spawn without `setsid` on Windows; add the Windows CI job. Route: inline. Commit: 8de8d3c (deps+lock), f336466. Local: Windows clippy (ui, ipc, core, capture, dsp) and Linux fmt/clippy/tests green; CI run 50506597699 pending.
- [x] T2 merged into T1 (the app cannot compile on Windows without an IPC backend).
- [ ] T3 (S7) Windows tray icon reusing the pure tray logic. Route: worker (context backstop). Commit: 0e42a50 (tray-icon dep+lock), 73fe797. Local: eco-ui 121 tests, Windows clippy eco-ui, Linux workspace clippy/tests/fmt green; CI run 50507232000 pending; real behavior needs the laptop (T8). Left click opens the window (Windows convention); right click opens the menu.
- [ ] T4 (S8) Clipboard (arboard) and notifications on Windows. Route: inline. Commit: 59dbdde. Local: Windows clippy eco-ui, eco-ui 121 tests, fmt green; toasts have no action callback on Windows (announce only); real behavior pending T8.
- [ ] T5 (S2) Global hotkey registered by Eco, configurable in Ajustes, default Ctrl+Alt+Espacio. Route: worker (context backstop). Commit: de0baa5 (dep+lock), 00298cc. Local: eco-core 68+9+10, eco-ui 135, eco 57 tests, Windows clippy ui+core, Linux workspace green; runtime pending T8.
- [x] T6 (S4) CI uploads a zip with eco.exe. Route: inline. Commit: 3d3158c (job `windows-package` on push to main / workflow_dispatch; zip has eco.exe, eco-gui.exe, README, licenses; new bin `eco-gui` = window under the Windows GUI subsystem, logs to serve.log). Pending: first packaged run.
- [ ] T7 (S9) README Windows section. Route: inline. Commit: —
- [x] T9 (S4) Windows data in %LOCALAPPDATA% (non-roaming) instead of %APPDATA%; Linux unchanged (directories gives the same XDG dir). Route: inline. Commit: see git log "fix(core): keep Eco data".
- [ ] T10 (S10) IPC `show` request; a second `eco`/`eco-gui` launch asks the running instance to show its window and exits 0. Route: worker A. Commit: see `feat: a second launch shows the running window`. Local: eco-ipc 6+7, eco 60, workspace green; Windows clippy eco-ipc.
- [ ] T11 (S11) «Iniciar con Windows» switch in Ajustes (HKCU Run entry → eco-gui.exe), Windows only. Route: worker B. Commit: 611ab4b (winreg+lock), c14a664. Local: eco-ui 144, Windows clippy eco-ui.
- [x] T12 (S6, S11, S4) Harden after review advisories (L12): Windows IPC without helper threads (non-blocking read/write with a deadline, so silent/slow peers neither leak threads/handles nor block writes; transient accept errors do not kill the accept loop); autostart can be turned off when eco-gui.exe is missing and shows a stale Run entry; eco-gui logs startup failures somewhere visible. Route: worker. Commit: 832d57e, a5b79cd. Local: workspace green, Windows clippy ipc+ui; Windows runtime of PIPE_NOWAIT reads proven only by CI.
- [x] T13 (S12, S1) Vulkan backend in the Windows package (branch feat/vulkan): SDK 1.4.341.1 pinned, explicit error when no Vulkan GPU exists. Route: inline. Commit: 7682845..HEAD.
- [x] T14 (commit 06704af; checked on a Windows runner, CI 52574352117) Remove the duplicated window buttons on Windows. User (2026-12-23): «observo que la ventana de windows tiene los botones de minimizar, maximizar y cerrar, es decir están duplicados por eco y por windows, pero eso lo podemos corregir después». See `window_options` and `TitleBarButton` in crates/ui/src/app.rs.
- [ ] T8 (S1, S3) User manual test on the laptop; then Vulkan benchmark (later). Route: user. Commit: —

## Manual tests on the laptop (T8, next session)

The user has no access to the laptop in this session (L9); everything below waits for it.

1. Download `eco-windows-x86_64.zip` from the latest CI run (job «Windows package (eco.zip)»; as of 1ddd22f: https://github.com/Angelbyte96/Eco/actions/runs/51453994354, artifact kept 30 days), unzip to `%LOCALAPPDATA%\Programs\Eco`, run `eco.exe models download`.
2. Open `eco-gui.exe` by double click: the window opens with no console window; SmartScreen warning is expected once.
3. Notification-area icon: gray at rest; right click shows Grabar, Ver transcripción, Copiar, Historial, Ajustes, Salir; left click opens the window.
4. Hotkey Ctrl+Alt+Espacio starts recording (icon red), again stops it (animation, then green check ~3 s, then gray); text appears in Historial.
5. Auto-copy: paste in Notepad after a dictation; a toast «Transcripción lista» appears (no Copiar button on Windows).
6. Ajustes → «Atajo global»: switch to Ctrl+Shift+Espacio, it works immediately and survives a restart; pick a combination another app owns (if any) → notice and the previous one keeps working.
7. `eco.exe toggle-dictado` from PowerShell with the window open toggles recording; with Eco closed it starts the window without a console.
8. `%LOCALAPPDATA%\eco\data\serve.log` exists and logs the session (no console needed).
9. «Salir» from the icon menu removes the icon and ends the process.
10. Open eco-gui.exe again from Start while Eco runs hidden: the existing window appears (S10).
11. Ajustes → «Iniciar con Windows» on, sign out/in: Eco starts hidden in the tray; off removes it (S11).
12. Benchmark (S1, later): CPU transcription time for a ~10 s dictation with large-v3-turbo, to decide on a Vulkan feature.
13. Known limit (L16): with Eco open, connect with a script to `\\.\pipe\eco-<hash>` (see `serve.log`), send `eco-ipc/1 status` and never read; then `eco.exe toggle-dictado` must still answer within ~5 s. Record what happens.
14. Stale-path notice (R3-003): turn «Iniciar con Windows» on, then check Ajustes shows no «apunta a otra carpeta» notice for the same folder (path case or short-path spelling must not trigger it).

## Log

- L1. User (2026-12-19): «Actualmente me encuentro vía remota en mi celular, podemos comenzar lo del port de Eco para Windows?»
- L2. User answers (2026-12-19): S1-S4 options chosen as quoted above.
- L3. Explore map: gpui_platform 0.3.0 selects gpui_platform_windows automatically by target; workspace lint `unsafe_code = "forbid"` → prefer safe crates (named pipes, tray, hotkey); history `make_private` already no-op off Unix; ipc API is in `crates/ipc/src/unix.rs`.
- L22. Vulkan benchmark (CI 51460720457, Radeon iGPU, large-v3-turbo, same exe and text): 3 s audio 6.5 s vs 24.5 s CPU; 22 s audio 8.0-8.5 s vs 28.9 s; 55 s audio 8.1-8.3 s vs 26.6 s. From the window: 18.9 s audio in 12.1 s.
- L21. Zip of 1ddd22f (CI 51453994354) on the laptop, plugged-in state not recorded: the same recordings take 18.9 s and 19.7 s (CPU, large-v3-turbo; about 8x faster than L20). Whisper encodes a 30 s window, so short dictations cost about the same. Decision on Vulkan or a smaller model pending. Use this zip, not the earlier ones, for the rest of T8.
- L20. Zip of a90bc36 (CI 51451464308) transcribes both laptop recordings without crashing, but takes 147 s and 172 s for 4.5 s and 3.3 s of audio. Cause: the cmake crate 0.1.58 overrides CMAKE_<LANG>_FLAGS_RELEASE on MSVC without /O2. Fix: explicit Release flags in the package job (whisper-rs-sys forwards CMAKE_*), checked in CMakeCache; same variables in the README build steps.
- L19. Laptop test (2026-12-23, Ryzen 7 5700U): user: «cuando inicio el dictado con el atajo o desde le mismo programa, al finalizarlo y transcribirse en lugar de darme el texto se cierra completamente el programa.» Cause: exception c000001d at an EVEX (AVX-512) instruction; the CI runner built whisper.cpp with GGML_NATIVE=ON. Fix: GGML_NATIVE=OFF (AVX2) in the package job plus a CMakeCache check.
- L18. Final CI 50532770675 on 50042f6 ALL GREEN (Ubuntu, Windows clippy+tests, package 20 MB). Remaining: T8 on the laptop, then PR (user decision).
- L17. CI 50529229987 on 1f04d26 ALL GREEN. Native review review-0e1dd7f0f6b7e49d (9cfca4f..HEAD, risk/resilience/reliability): one correction R4-001 (busy/timed-out bind probe must mean AlreadyRunning) fixed in 50042f6 (7 diff lines), validated, APPROVED and acknowledged. Follow-ups (non-blocking): R1-001 TEMP fallback log uses a predictable name without O_EXCL/no-follow; R3-002 never-reading-client path untested on Windows; R3-003 stale Run detection compares paths as exact strings (case/short paths); R4-003 hotkey saved before registration (from the first review).
- L16. Diagnostic 50528213064: `toggle_status_and_quit_over_the_socket` hangs whenever it runs in the same process after `a_client_that_never_reads_its_reply_does_not_stop_the_server` (single-threaded and parallel); without that test the same sequence passed 20 rounds. interprocess 2.4.11 flushes dropped server pipes on one persistent process-wide linger thread (src/os/windows/linger_pool.rs), so a pipe whose client never reads blocks the queue and keeps later pipe instances alive. Decision: that test runs on Unix only; KNOWN LIMIT on Windows: a local client that never reads its reply can stall later IPC connections of the running instance (same user only). Revisit with real Windows (T8) — e.g. avoid the linger queue for server streams.
- L15. Diagnostic run 50523990659: the plain toggle/status/quit sequence passed 20 rounds on Windows; the suite hung in `a_client_that_never_reads_its_reply_does_not_stop_the_server` — a named-pipe write blocks until the peer reads (R1-001 confirmed) and the default connect waits forever (WaitNamedPipe unbounded), so the next client hung too. Fix: writes bounded by the same helper-thread 5 s limit as reads, connect uses ConnectWaitMode::Timeout(5 s). Diagnostic files removed.
- L14. CI 50511720840 (T12 non-blocking IPC) HUNG on Windows in `toggle_status_and_quit_over_the_socket` (>60 min; cancelled). PIPE_NOWAIT behavior could not be debugged blind, so the Windows IPC went back to the CI-proven helper-thread reads of 9cfca4f, keeping only the R4-002 transient-accept fix; the Test step now has timeout-minutes: 20. Advisories R1-001, R1-002/R4-001 and the 5 s silent-client stall stay as known limits (same-user local pipe only).
- L13. CI 50509895767 on 9cfca4f ALL GREEN: Ubuntu; Windows clippy + every test binary (ipc socket 7 passed incl. silent client 5.54 s, ui 142, eco 51...); package artifact eco-windows-x86_64 (20 MB zip, artifact id 17318379325). Runtime behavior still pending T8.
- L12. Native review review-0ba729d7f7ca23c1 (risk, resilience, reliability) APPROVED and acknowledged on 9cfca4f; 9 non-blocking advisories: R1-001 blocking reply write, R1-002/R4-001 leaked read thread+handle per silent peer, R3-ipc-silent-stall 5 s stall per silent client, R4-002 transient accept errors end the accept loop, R3-autostart-stale-run cannot turn off when exe missing, R4-004 stale Run path shown as on, R4-005 eco-gui startup failure invisible, R4-003 hotkey saved before registration (revert is async). T12 takes all but R4-003 (documented follow-up).
- L11. CI 50508296463: Windows clippy and all non-IPC tests green, package zip built; IPC tests failed «named pipes do not support I/O timeouts» → fixed f7c873b (helper-thread read bound) + silent-client test.
- L10. User (2026-12-19): «Exacto, quiero hacer lo más posible del port»; answers: S10 and S11 as quoted.
- L9. User (2026-12-19): «Recuerda que no tengo la laptop ahora mismo, si hay que verificar algo que sea en otra sesión, podemos acumular solo lo necesario para probar y hacerlo después.»
- L8. T5 design (worker): `Settings::hotkey` (default "ctrl+alt+space", serde default), `crates/ui/src/hotkey.rs` pure parse/presets (Ctrl+Alt+Espacio, Ctrl+Shift+Espacio, Ctrl+Alt+D, Win+Alt+Espacio), `hotkey/windows.rs` with `global-hotkey` 0.9 on the GPUI main thread; parent chose `DriverCommand::SetHotkey(String)` to persist the Ajustes choice (single settings path), reverting a combination Windows refuses.
- L7. Slice boundary: T4 (59dbdde) + T6 (3d3158c) form the third slice (~120 lines).
- L6. Slice boundary: T3 (0e42a50, 73fe797, ~560 authored lines) is the second review slice.
- L5. Slice boundary: T1 is the first review slice (~591 authored lines incl. the new `crates/ipc/src/windows.rs`); later tasks start a new slice.
- L4. Local evidence: `cargo check/clippy --target x86_64-pc-windows-msvc` works here for core, dsp, capture, ipc, ui; history (bundled sqlite) and transcribe (whisper.cpp) need the MSVC toolchain, so only CI proves them. cpal's `pipewire` feature is a no-op on Windows (target-gated dep). Open point: eco.exe is a console binary, so launching the window may show a console; handle in T5/T6 (the hotkey makes `toggle-dictado` unnecessary on Windows).
