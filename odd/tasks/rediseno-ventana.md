# Eco — Rediseño de la ventana y de Ajustes (cristal con pestañas)

Redesign of the GPUI window following the chosen artboard design/eco-rediseno/01-cristal-pestanas.html.
Branch feat/rediseno from main bad1353. Visual spec: the artboard; behaviour of dictation, history and settings stays the same.

## Specs

- S1 Style (L1): "considera un diseño tipo glass me parece ¿Qué es el que tiene Jendel Shell GPUI? Me gusta como se ve todo con marcos transparentes y demás." — translucent panels with thin light borders over a soft background drawn by the app with the logo colours (#39ffb0 → #3ee8ff). GPUI 0.3 cannot blur what lies behind an element, so the background itself is soft (no backdrop blur).
- S2 Tabs (L2: artboard 01 «Cristal con pestañas»): the top bar holds the brand on the left, the tabs «Dictar», «Historial», «Ajustes» in the centre and minimize/maximize/close on the right; exactly one tab is shown at a time. The bar still drags the window and a double click maximizes (indicador-barra S8). The tray lines «Ver transcripción», «Historial», «Ajustes» open the matching tab. History and settings tabs are reachable only while idle or ready (as the old buttons); a new recording returns to «Dictar».
- S3 Dictar tab: a glass card with the status chip (Listo / Grabando / Transcribiendo… N % / Error…), a large round record button labelled «Grabar» / «Detener», the timer, a fixed-height slot with the level meter or the progress bar, and chips with the settings in use (idioma, aceleración when built with CUDA, «Copia automática» when on). Below it a «Transcripción» card with «Corregí el texto antes de copiarlo.», the editor and «Copiar» / «Copiado ✓», shown whenever there is text (ready or an entry opened from the history). Errors, the model download box and notices stay visible in this tab with their existing buttons («Reintentar», «Entendido», «Descargar modelos»).
- S4 Historial tab: one glass card «Historial · más reciente primero» with «Borrar:» 1 día / 7 días / 30 días / Todo (two clicks, «¿Seguro? Borrar todo») and rows date · duration · «sin audio» · preview · «Ver» · «Copiar». «Ver» opens the entry in the Dictar tab editor.
- S5 Ajustes tab: glass cards «Dictado» (Copiar automáticamente al terminar as a switch, Micrófono, Idioma), «Almacenamiento» (Conservar audios, Conservar historial, «Audios: N MB» + «Borrar audios ahora»), «Rendimiento» (Aceleración, CUDA builds only), with segmented choices; the unplugged-microphone warning stays.
- S6 Docs: README describes the tabs and the new look.

## Tasks

- [x] T1 S2 S3 — Presenter: tabs replace the settings/history toggles and the show/hide transcript button; settings chips; tests — inline — commit: (this commit)
- [x] T2 S1 S2 S3 S4 S5 — GPUI view: glass background and panels, top bar with tabs, Dictar hero, history and settings cards — inline — commit: (this commit)
- [x] T3 S6 — README — inline — commit: (this commit)
- [x] T5 — Verify advisories: «Borrar:» label, per-row «Copiado ✓», verifier probe tests — inline — commit: (this commit)
- [ ] T4 — User visual check of the running app (Wayland, the agent cannot screenshot it) — user — commit: n/a

## Log

- L1 User (2026-12-15, verbatim): "Vamos ahora con el rediseño de la ventana principal y de ajustes quiero que me des tres opciones de diseño y yo te comentaré cuál es la que quiero entre ellas considera un diseño tipo glass me parece ¿Qué es el que tiene Jendel Shell GPUI? Me gusta como se ve todo con marcos transparentes y demás."
- L2 Design design/eco-rediseno/ with 01-cristal-pestanas.html (chosen, handed off to implement on 2026-12-15), 02-riel-lateral.html and 03-compacta-orbe.html (alternatives).
- L3 T1-T3 evidence (2026-12-15): RED — new presenter tests failed to compile (no Tab, tabs_enabled, settings_chips, SettingsGroup); GREEN — workspace 321 passed, 4 ignored; clippy clean; release cuda build OK. Removed: Action::ShowTranscript/HideTranscript/ToggleSettings/ToggleHistory, UiState settings_open/history_open/transcript_open, Panel. The transcript card shows whenever there is text; leaving «Dictar» saves the edit of an open history entry (replaces «Ocultar transcripción»). Microphone choices stay segmented (GPUI has no native select). The header no longer drags (only the top bar). The agent could not screenshot the app: gentle-screen needs X11 and the session is Wayland; visual check is T4.
- L4 gentle-ai-verify (2026-12-15, at 230533d): S1 S2 S3 S5 S6 PASS; S4 PARTIAL — delete label read «Borrar historial:» (spec «Borrar:») and a history row's «Copiar» showed no «Copiado ✓». Unverified: pixel appearance and WM behaviour (needs T4). Fixed in T5: label «Borrar:», `history_copy_label` + `copied_entry` (only the copied row reads «Copiado ✓» for ~2 s), the verifier's 4 probe tests added. RED: history_copy_label missing → GREEN: workspace 326 passed, 4 ignored; clippy clean; release cuda OK.
- L5 User (2026-12-15, verbatim): "De acuerdo, lo abrí por unos momentos y al parecer se ve bien, todavía tengo que hacer las pruebas que me comentaste, así que guarda todas las pruebas que me indicaste realizar en Engra y las vamos a realizar en otra sesión, tal vez más tarde o mañana." T4 checklist saved in Engram topic odd/rediseno-ventana/tasks: glass effect, tabs (gating while recording, back to Dictar), short dictation (red button, meter, progress, Transcripción card + «Copiado ✓»), Historial («Ver», row «Copiado ✓», «Todo» two clicks), Ajustes (switch, segmented choices, «Borrar audios ahora»), top bar drag/double click/min/max/close.
