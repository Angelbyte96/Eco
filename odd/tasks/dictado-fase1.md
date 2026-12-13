# Eco — Fase 1: modo Dictado

Desktop app in Rust (GPUI) that records the microphone and transcribes Spanish locally with whisper.cpp.
Target: Ubuntu GNOME on Wayland + PipeWire; OS-specific code isolated for a later Windows port.
Project/binary name: `eco` (data in `~/.local/share/eco/`). License: MIT OR Apache-2.0. Repo: github.com/Angelbyte96/Eco (public).

## Specs

- S1 Workspace: "`crates/core` — lógica sin UI: sesión de grabación, pipeline de transcripción, historial. Expone una API y eventos (canal) que la UI consume." / "`crates/capture` — trait `AudioSource` + implementación de micrófono." / "`crates/transcribe` — wrapper de Whisper + VAD." / "`crates/ui` (binario) — UI en **GPUI**." / "Lo específico del SO vive en su propio crate."
- S2 Recording: "**Inicio y fin manual.** La grabación empieza y termina SOLO cuando yo lo indico (botón o atajo). **Prohibido** el auto-stop por silencio: hago pausas largas mientras pienso." / "Grabar una sola vez en formato sin pérdida y derivar todo lo demás de ese archivo."
- S3 Device recovery: "Recuperación automática si el micrófono se desconecta o cambia el dispositivo por defecto (reconectar y avisar en la UI, sin perder lo ya grabado)."
- S4 Transcription: "`whisper-rs` con el modelo **ggml large-v3-turbo**, idioma fijo `es`. Soporte opcional de GPU (CUDA) por feature flag; por defecto CPU." / VAD: "Objetivo: omitir los tramos de silencio para evitar alucinaciones de Whisper." / Remuestreo "`rubato` a 16 kHz mono para Whisper."
- S5 Models: "descarga en primer arranque a `~/.local/share/vozlocal/models/` con barra de progreso y verificación de checksum. No meter modelos al repo." (path becomes `~/.local/share/eco/models/`)
- S6 IPC: "El binario acepta `vozlocal toggle-dictado`, que envía el comando por socket Unix a la instancia en ejecución (si no hay instancia, la arranca)." (command becomes `eco toggle-dictado`) + README GNOME custom shortcut and `gsettings`.
- S7 UI states: "**Grabando:** punto rojo, cronómetro, medidor de nivel del micrófono, botón Detener." / "**Transcribiendo:** indicador de progreso (porcentaje o segmentos procesados). La UI nunca se congela" / "**Listo ✓:** check visible + botones **Ver transcripción** y **Copiar**." / "La UI solo se redibuja cuando cambia el estado (el medidor de nivel es lo único que se actualiza en vivo mientras se graba)."
- S8 "**Ver transcripción:** panel con el texto editable para corregir antes de copiar."
- S9 "**Copiar:** copia al portapapeles; el botón cambia a "Copiado ✓" ~2 s."
- S10 "**Notificación del sistema** al terminar ("Transcripción lista") con acción Copiar, útil cuando la ventana está oculta."
- S11 "**Ajuste "Copiar automáticamente al terminar"**, apagado por defecto."
- S12 "**Historial:** cada dictado guarda fecha, duración, ruta del audio y texto (incluyendo ediciones). Lista simple en la UI con ver/copiar."
- S13 "**Selector de micrófono** en ajustes (por defecto, el del sistema)."
- S14 "**Manejo de errores visibles:** sin micrófono, sin modelo descargado, permiso denegado, disco lleno. Mensajes claros en español."
- S15 Non-functional: "Toda la UI en español." / "el modelo se carga en segundo plano tras abrir la ventana (indica "Cargando modelo…" si intento transcribir antes)." / "Sin `unwrap()` en rutas de producción; errores con `thiserror`/`anyhow`." / "Logs con `tracing`."
- S16 Tests: "Tests unitarios para: máquina de estados de la sesión, remuestreo, filtrado VAD, historial. Un test de integración que transcriba un WAV corto de ejemplo en español (marcado `#[ignore]` si requiere el modelo)."
- S17 Out of scope: "Modo Entorno (audio del sistema, mute, pistas separadas), modo Convertir, Windows, empaquetado (.deb/AppImage). Solo deja los traits y módulos vacíos o documentados para que encajen después."
- S18 Process: "Al final de cada paso: `cargo build`, `cargo clippy -- -D warnings`, `cargo test`, y dime cómo probarlo manualmente." / README with apt deps, model download, shortcut setup, usage.
- S20 Acceleration setting (user, 2026-12-13, L11): "supongo que en la UI podré seleccionar que use la GPU no?" → approved: settings option "Aceleración: Automática / CPU / GPU", shown only when built with `cuda`; Automática uses GPU and falls back to CPU (with a visible notice) if GPU init fails.
- S19 Acceptance: "Desde cualquier app, pulso mi atajo, hablo 2 minutos con pausas largas, vuelvo a pulsar el atajo, y en segundos recibo una notificación "Transcripción lista". La app muestra el check, puedo ver y corregir el texto en español, copiarlo, y queda guardado en el historial. Nunca se cortó la grabación por mis pausas."

## Tasks

- [x] T1 S1 S2 S3 S5(paths) S15 S16(state machine) S18 — Workspace + mic capture to WAV from CLI (`eco record`) — inline — commit: e54b0cf
- [x] T2 S4 S5 S16(resample, VAD, integration) — Transcribe WAV with whisper-rs + VAD from CLI; model download with checksum — inline — commit: 499f796 + fix 650a067
- [ ] T3 S6 — IPC Unix socket + `eco toggle-dictado` — inline — commit: pending
- [ ] T4 S7 S8 S14 S15 — GPUI UI with the three states — inline — commit: pending
- [ ] T5 S9-S13 S16(history) S20 S18 S19 — Clipboard, notification, history, settings, README final — inline — commit: pending

## Log

- L1 (user, original request, verbatim summary pointer): see Engram `odd/dictado-fase1/tasks`; the full brief is the "Fase 1 — App de grabación y transcripción local (modo Dictado)" message. Key verbatim lines are quoted in S1–S19.
- L2 Decisions (user): repo public; name `eco`; license MIT OR Apache-2.0; plan approved, start with step (a).
- L3 Evidence: crates verified 2026-12-12: gpui 0.3.0, cpal 0.18.2, rubato 5.1.1, hound 3.5.1, whisper-rs 0.16.0 (exposes whisper.cpp VAD), arboard 3.7.0 (feature wayland-data-control), notify-rust 4.19.0, rusqlite 0.44.0. gpui-component 0.13.0 depends on `gpui-pre =0.3.16`, NOT gpui 0.3.0 → multiline editor needs own implementation or a different gpui source (decide in T4).
- L4 Models (HF LFS sha256): ggml-large-v3-turbo.bin 1624555275 B 1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69; ggml-silero-v6.2.0.bin 885098 B 2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987.
- L5 Environment blocker: no passwordless sudo; missing libasound2-dev, cmake, libclang-dev, wayland/vulkan dev libs. User asked to run apt install. pkg-config on PATH is Homebrew's (may not see /usr/lib/x86_64-linux-gnu/pkgconfig).
- L6 Progress T1: repo created (public, main pushed with licenses), branch feat/dictado-fase1. eco-dsp (9 tests) and eco-core (19 tests incl. state machine) green + clippy clean. eco-capture (MicSource with PipeWire host + reconnection supervisor, Recorder lossless f32 WAV, 5 tests) and app `eco record`/`eco devices` written but NOT compiled: blocked on apt deps (libasound2-dev, libpipewire-0.3-dev, clang/libclang-dev, cmake). cpal 0.18 `pipewire` feature makes default_host prefer PipeWire.
- L7 T1 verified: apt deps installed by user; cargo build, clippy --all-targets -D warnings, test (dsp 9, core 19, capture 5) green. `eco devices` lists PipeWire nodes; `eco record` wrote a valid 48 kHz stereo f32 WAV (142336 frames ≈ 3 s). Peak 0.0, but pw-record also reads 0.0 → mic muted at source, not an Eco defect. Follow-up for T5 selector: PipeWire lists sinks (default_sink, outputs) among input devices; filter them.
- L8 T2 verified 2026-12-13: new crate eco-transcribe (models: .part download + size + SHA-256 then rename; vad: Silero via whisper.cpp + pure span merge/extract; transcriber: large-v3-turbo, language es, beam 5, progress + cancel; audio: WAV → 16 kHz mono). CLI `eco models download|status`, `eco transcribe <wav>`; feature `cuda`. Build, clippy -D warnings, tests (dsp 9, core 19, capture 5, transcribe 18) green; ignored integration test passes on LibriVox PD fixture (Quevedo, 17.5 s + injected 8 s pause). Full 86 s poem: CPU 45 s, CUDA 2.8 s. Build needs `PKG_CONFIG=/usr/bin/pkg-config` (Homebrew pkg-config on PATH).
- L9 T2 review: independent verify PASS S4 S5 S15 S16. Native RDD review (risk/resilience/reliability) required one correction R4-001 (concurrent downloads shared the same `.part`) → fixed in 650a067 with per-install unique temp file + atomic persist; RED observed on old code, GREEN after; review approved and acknowledged (lineage review-c3fc8aa8f6338b3b). Slice boundary: T1+T2 ≈ 3.3k authored lines on the branch; split delivery when publishing.
- L10 Follow-ups (non-blocking advisories): (a) `is_installed` checks size only — add `eco models verify` or re-hash on mismatch/load failure (R1-001/R3-001/R4-002); (b) with `cuda`, fall back to CPU if GPU init fails (R4-003); (c) resume interrupted downloads with HTTP Range (R4-004); (d) `eco transcribe` should open the WAV before loading the model (R3-003); (e) integration test should also assert silence → empty text (R3-002; verifier drafted `silence_produces_no_text`); (f) `models status` should not create dirs.
- L11 User (verbatim): "Listo, funciona, pero usó la CPU, supongo que en la UI podré seleccionar que use la GPU no?" — manual test OK (17.5 s audio, transcribed on CPU in 10.9 s). Decision: add S20 to T5 (chosen option "Sí, en T5 con los ajustes"); T3 continues now.
