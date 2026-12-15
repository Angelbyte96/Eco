# Eco — Indicador en la barra superior

Eco lives in the GNOME top bar (StatusNotifierItem, shown by the ubuntu-appindicators extension) with the chosen neon logo;
the main window is only opened for reviewing text, history and settings. Branch feat/indicador-barra from main de7265c.

## Specs

- S1 Logo (L2, L3): "Un micrófono pero con un estilo tal vez neón o algo similar para hacer alusión a lo que es eco." / "yo me iría por el de onda en la cápsula, el diseño número 3." — the logo is design/eco-logo/03-onda-en-capsula.html (full neon badge: svg/03-onda-en-capsula.svg; single-colour top-bar glyph: svg/03-onda-en-capsula-barra.svg). 01 and 02 are alternatives, not used.
- S2 Indicator states (L1): gray glyph at rest; red glyph with a dot while recording; brand-colour glyph that moves while transcribing; green check for a few seconds when the text is ready, then back to rest.
- S3 Click and menu (L4 «Empieza o detiene la grabación (recomendado)», amended by L6): the agreed fallback applies — the ubuntu-appindicators extension opens the menu on a single left click, so the menu is the main interaction and its FIRST item is «Grabar» / «Detener» (label follows the state). Double click (SNI Activate) and middle click (SecondaryActivate) also start or stop recording. The menu offers Grabar/Detener, Ver transcripción, Copiar, Historial, Ajustes and Salir, and is never empty.
- S4 Startup (L4 «Solo el ícono en la barra (recomendado)»): when Eco starts (shortcut or launcher) only the top-bar icon appears; the window stays hidden until opened from the menu (Ver transcripción, Historial or Ajustes open it on that section).
- S5 Closing (L4 «Se oculta y Eco sigue en la barra (recomendado)»): closing the window with the X hides it; Eco keeps running in the bar and the shortcut keeps working. «Salir» in the menu quits Eco completely.
- S6 App icon (L4 «Sí, en el mismo trabajo»): the full neon logo is the application icon (launcher and window list) through a .desktop file.
- S7 Docs: README describes the top-bar icon, its states, the menu, the hidden window and installing the .desktop file and icon.

## Tasks

- [x] T1 — Technical map: tray crate on GNOME/Wayland, GPUI window hide/show/close, driver state events — gentle-ai-explore — commit: n/a
- [x] T2 S1 S6 S7(icon) — Logo assets in the repo, app icon + .desktop (`eco install-desktop`) — worker (context backstop) — commit: 9051bb8
- [x] T3 S2 S3 S7(tray) — Top-bar indicator (ksni) with states and menu wired to the driver — worker — commit: 0d4198c
- [x] T4 S4 S5 S7(window) — Start hidden, X hides, menu reopens sections, Salir quits — worker — commit: 1cee9de
- [ ] T5 — Independent verification (new dependency ksni, item 5) — gentle-ai-verify — commit: n/a

## Log

- L1 (from the 2026-12-13 plan, Engram eco/next-session-plan, not verbatim): compact indicator instead of the main window — Eco logo/mic, processing animation after stopping by clicking the same icon, green check for a few seconds, then back to the Eco icon with access to the transcript; AppIndicator/StatusNotifierItem chosen over a GNOME Shell extension or floating window.
- L2 (user, 2026-12-14, verbatim): "De acuerdo, vamos con el punto 1. Sobre el logo, tu lo puedes realizar, me puedes dar unas tres propuestas tal vez con SVG. Tienes toda libertad creativa. Y sobre lo que me gustaría sería... Un micrófono pero con un estilo tal vez neón o algo similar para hacer alusión a lo que es eco."
- L3 (user, 2026-12-14, verbatim): "Ya vi los diseños que hiciste y los tres están muy, muy bien, pero hay que decidir uno, entonces yo me iría por el de onda en la cápsula, el diseño número 3." Design design/eco-logo/ (01-tubo-de-neon, 02-eco-repetido, 03-onda-en-capsula); chosen: 03-onda-en-capsula; 01 and 02 are alternatives.
- L4 (user answers, 2026-12-14, verbatim): "1. Cuando Eco arranca (desde el atajo o al abrirlo), ¿qué aparece? — Solo el ícono en la barra (recomendado) 2. Si cerrás la ventana con la X, ¿qué pasa? — Se oculta y Eco sigue en la barra (recomendado) 3. ¿Qué hace el clic izquierdo sobre el ícono? — Empieza o detiene la grabación (recomendado) 4. ¿Usamos también el logo en neón como ícono de la aplicación (lanzador y lista de ventanas)? — Sí, en el mismo trabajo"
- L5 Environment: ubuntu-appindicators@ubuntu.com enabled; session Wayland (GNOME). Build with PKG_CONFIG=/usr/bin/pkg-config; never cargo fmt.
- L6 T1 technical map (explorer, 2026-12-14): ksni 0.3.9 (zbus 5, MSRV 1.80; `blocking` feature; Icon = ARGB32 network order; `Handle::update` sync; menu callbacks must only send on a channel). ubuntu-appindicators source: single left click waits doubleClickTime then toggles the MENU (indicatorStatusIcon.js:396-403); only a double click calls Activate (:388-389); middle click → SecondaryActivate (:423-428); left click does nothing if the menu is empty (:436-443); icon name wins over pixmap (appIndicator.js:1525-1534). GPUI 0.3.0: Linux quits on last window close unless `Application::with_quit_mode(QuitMode::Explicit)` (app.rs:296-298, 3584-3590); no hide/show API and `WindowOptions.show` is ignored on Wayland → «hidden» = no window object, reopen with open_window; `WindowOptions.app_id` sets the Wayland app_id (icon field is X11-only) → .desktop basename must equal app_id. resvg/usvg 0.49 + tiny-skia already in Cargo.lock via gpui (premultiplied RGBA → unpremultiply before ARGB). Repo wiring: crates/app/src/ui.rs:26-51 creates driver channels; crates/ui/src/app.rs:48-98 window + quit-on-empty; DriverEvent/Command in crates/core/src/driver.rs:60-107; states in crates/core/src/session.rs:11-25. Decision: S3 fallback to the menu as agreed in L4 (single click cannot toggle here); double/middle click toggle as extras.
- L7 Evidence T2-T4 (worker): RED observed per task (desktop 6 failing, tray 14 failing, presenter open 2 failing, ui_commands 1 failing), then GREEN; workspace 292 passed, 4 ignored (baseline 268); clippy -D warnings clean; release cuda build exit 0. install-desktop smoke in scratch HOME/XDG_DATA_HOME wrote applications/eco.desktop + icons/hicolor/scalable/apps/eco.svg. Headless smoke (no session bus) exercised only the degraded path: tray unavailable → window opens; IPC status/quit OK. Unverified: tray pixels, menu clicks, hidden start with a live tray, reopen after X, Salir — need the user's Wayland session. Slice note: T2-T4 ≈1.4k authored lines in 3 commits.
