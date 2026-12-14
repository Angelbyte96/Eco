# Eco — Indicador en la barra superior

Eco lives in the GNOME top bar (StatusNotifierItem, shown by the ubuntu-appindicators extension) with the chosen neon logo;
the main window is only opened for reviewing text, history and settings. Branch feat/indicador-barra from main de7265c.

## Specs

- S1 Logo (L2, L3): "Un micrófono pero con un estilo tal vez neón o algo similar para hacer alusión a lo que es eco." / "yo me iría por el de onda en la cápsula, el diseño número 3." — the logo is design/eco-logo/03-onda-en-capsula.html (full neon badge: svg/03-onda-en-capsula.svg; single-colour top-bar glyph: svg/03-onda-en-capsula-barra.svg). 01 and 02 are alternatives, not used.
- S2 Indicator states (L1): gray glyph at rest; red glyph with a dot while recording; brand-colour glyph that moves while transcribing; green check for a few seconds when the text is ready, then back to rest.
- S3 Click and menu (L4 «Empieza o detiene la grabación (recomendado)»): left click on the icon starts or stops recording; the menu offers Grabar/Detener, Ver transcripción, Copiar, Historial, Ajustes and Salir. If the GNOME extension does not deliver left clicks, tell the user and fall back to the menu.
- S4 Startup (L4 «Solo el ícono en la barra (recomendado)»): when Eco starts (shortcut or launcher) only the top-bar icon appears; the window stays hidden until opened from the menu (Ver transcripción, Historial or Ajustes open it on that section).
- S5 Closing (L4 «Se oculta y Eco sigue en la barra (recomendado)»): closing the window with the X hides it; Eco keeps running in the bar and the shortcut keeps working. «Salir» in the menu quits Eco completely.
- S6 App icon (L4 «Sí, en el mismo trabajo»): the full neon logo is the application icon (launcher and window list) through a .desktop file.
- S7 Docs: README describes the top-bar icon, its states, the menu, the hidden window and installing the .desktop file and icon.

## Tasks

- [ ] T1 — Technical map: tray crate on GNOME/Wayland, GPUI window hide/show/close, driver state events — gentle-ai-explore — commit: n/a
- [ ] T2 S1 S6 S7(icon) — Logo assets in the repo, app icon + .desktop — inline — commit:
- [ ] T3 S2 S3 S7(tray) — Top-bar indicator with states and menu wired to the driver — route after T1 — commit:
- [ ] T4 S4 S5 S7(window) — Start hidden, X hides, menu reopens sections, Salir quits — route after T1 — commit:

## Log

- L1 (from the 2026-12-13 plan, Engram eco/next-session-plan, not verbatim): compact indicator instead of the main window — Eco logo/mic, processing animation after stopping by clicking the same icon, green check for a few seconds, then back to the Eco icon with access to the transcript; AppIndicator/StatusNotifierItem chosen over a GNOME Shell extension or floating window.
- L2 (user, 2026-12-14, verbatim): "De acuerdo, vamos con el punto 1. Sobre el logo, tu lo puedes realizar, me puedes dar unas tres propuestas tal vez con SVG. Tienes toda libertad creativa. Y sobre lo que me gustaría sería... Un micrófono pero con un estilo tal vez neón o algo similar para hacer alusión a lo que es eco."
- L3 (user, 2026-12-14, verbatim): "Ya vi los diseños que hiciste y los tres están muy, muy bien, pero hay que decidir uno, entonces yo me iría por el de onda en la cápsula, el diseño número 3." Design design/eco-logo/ (01-tubo-de-neon, 02-eco-repetido, 03-onda-en-capsula); chosen: 03-onda-en-capsula; 01 and 02 are alternatives.
- L4 (user answers, 2026-12-14, verbatim): "1. Cuando Eco arranca (desde el atajo o al abrirlo), ¿qué aparece? — Solo el ícono en la barra (recomendado) 2. Si cerrás la ventana con la X, ¿qué pasa? — Se oculta y Eco sigue en la barra (recomendado) 3. ¿Qué hace el clic izquierdo sobre el ícono? — Empieza o detiene la grabación (recomendado) 4. ¿Usamos también el logo en neón como ícono de la aplicación (lanzador y lista de ventanas)? — Sí, en el mismo trabajo"
- L5 Environment: ubuntu-appindicators@ubuntu.com enabled; session Wayland (GNOME). Build with PKG_CONFIG=/usr/bin/pkg-config; never cargo fmt.
