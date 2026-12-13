# Eco — Limpieza de audios

Dictation saves every recording as a lossless f32 WAV in `~/.local/share/eco/recordings/` (34 files = 381 MB on 2026-12-13) and nothing deletes them.
This feature adds automatic age-based cleanup plus a manual button, keeping the transcribed text in the history.
High risk: it deletes user files (Task Size item 1).

## Specs

- S1 Need (L1): "si me parece buena idea que tengamos un modo de limpieza" / "sí necesito que haya algo de limpieza."
- S2 Age-based and manual (L2): "Prefiero que sea por antiguedad pero tambíen tener la opción o posibilidad de realizarlo manualmente."
- S3 Age = calendar days before today, local time (L1, L2 "Días anteriores a hoy"): "los audios por ejemplo del día 12 de diciembre ya se puedan borrar" — on the 13th, with "1 día", audio recorded on the 12th or earlier is deleted; audio recorded today is kept. With N days, audio whose local recording date is on or before today minus N days is deleted. The age comes from the history entry's date.
- S4 Setting (L2 "Sí: 1 día / 7 días / 30 días / Nunca"): Ajustes row "Conservar audios" with the choices «1 día», «7 días», «30 días», «Nunca»; default «1 día»; «Nunca» disables automatic cleanup. Persisted in `settings.json`; an existing file without the field gets «1 día».
- S5 When (agreed in L2): automatic cleanup runs when Eco starts and after each dictation is saved to the history. It never blocks the UI.
- S6 Manual button (L2 "Sí, mostrando cuánto ocupan"): Ajustes shows «Borrar audios ahora» together with how much space the deletable audios use (for example «Audios: 381 MB»). Pressing it deletes every deletable audio regardless of age, and the shown size updates afterwards.
- S7 Never deleted (agreed in L2): the audio of a dictation without text (failed or still pending) and the file of the recording or transcription in progress. Only audio referenced by history entries is considered: other files in `recordings/` (for example from `eco record`) are never touched.
- S8 History keeps the text (agreed in L2): deleting the audio never deletes the history entry or its text; the history row shows that the audio was deleted («sin audio»). No database migration that rewrites existing rows.
- S9 Errors: a file that cannot be deleted (permissions, already missing) never stops Eco; it is logged with `tracing`, and the manual button shows a Spanish notice if something could not be deleted. An already-missing file counts as deleted.
- S10 Docs: README describes the setting, the button, what is never deleted, and the default.

## Tasks

- [x] T1 S1-S10 — Retention setting, cleanup policy (pure, tested), driver auto/manual cleanup, Ajustes row + button with size, history «sin audio», README — worker — commit: (pending, uncommitted)
- [x] T2 S3 S6 S7 S8 S9 — Independent verification (high risk: deletes user files) — gentle-ai-verify — commit: n/a
- [x] T3 S6 S7 — Hardening from verification: A1 only paths inside recordings/, A2 shared paths kept if any entry protects them, A3 size refresh after every save; add verifier probe tests — worker — commit: a4529ef (core policy + probe), 40d7819 (driver/ui/README)

- [x] T4 S7 S9 S6 — Fix review advisories before the PR: R1-001, R1-002, R4-002, R3-001 + tests R3-002, R3-003 (R3-004, R4-001 deferred) — worker + inline — commit: 6116fa8, correction 1cb0479, 7234872

## Log

- L1 (user, 2026-12-13, verbatim): "Ok, sobre los audios, si me parece buena idea que tengamos un modo de limpieza. Yo vería que a partir de... Un día de antigüedad de diferencia, es decir, los audios por ejemplo del día 12 de diciembre ya se puedan borrar, o me de la sugerencia de borrarlos, porque si no se nos va a llenar bastante la carpeta. con grabaciones porque si lo usaré constante o como ves tú si también añadimos el borrado manual, o sea como de que me borre los últimos Me conserves los últimos 10, tal vez, y el resto me los borra. Ahí, no sé, necesito tu opinión, qué ves mejor, pero sí necesito que haya algo de limpieza."
- L2 (user answers, 2026-12-13, verbatim): "1. ¿Cómo querés que se limpien los audios? — (custom) Prefiero que sea por antiguedad pero tambíen tener la opción o posibilidad de realizarlo manualmente. 2. ¿Qué cuenta como «un día de antigüedad»? — Días anteriores a hoy (recomendado) 3. ¿El plazo se puede cambiar en Ajustes? — Sí: 1 día / 7 días / 30 días / Nunca 4. ¿Agregamos el botón «Borrar audios ahora» en Ajustes? — Sí, mostrando cuánto ocupan". Agreed design proposed alongside: runs at startup and after each dictation; text stays; never delete audio of a failed dictation without text.
- L3 Environment: build with `PKG_CONFIG=/usr/bin/pkg-config`; never run `cargo fmt --all` (repo is ~120-column, no rustfmt.toml; default fmt rewrites unrelated files).
- L4 Evidence (T1 worker, 2026-12-13): RED core 10 failing / ui 3 failing, then GREEN; workspace 179 passed, 4 ignored; clippy clean. Dates: history `created_at` is RFC 3339 from chrono::Local; the entry's own offset gives its date. Entries with unparsable dates are never deleted.
- L5 Evidence (T2 verifier, 2026-12-13): S1-S10 pass, no blockers; workspace 179 passed, 4 ignored; clippy clean. Follow-ups: A1 history path outside recordings/ would be deleted; A2 duplicate audio_path rows; A3 stale «Audios» size when the automatic plan is empty; A4 `Path::exists` per history row on the render thread (deferred, low impact). A1-A3 → T3.
- L6 Native review (2026-12-13) of 40d7819 (base a4529ef), escalated item 1, lenses risk/resilience/reliability: APPROVED, lineage review-383f76164db3e6e9, authority burned. 8 non-blocking advisory findings: R1-001 dangling symlink escape via missing-file shortcut; R1-002 unparsable-date rows dropped so they cannot protect a shared path; R3-001 manual cleanup with empty plan emits no usage refresh; R3-002 no driver test for shared path with a text-less row; R3-003 no test for last_audio protection while Transcribing/WaitingForModel; R3-004 path.exists per history row on render thread (=A4); R4-001 post-save usage/plan work grows with history and runs on the driver thread; R4-002 recordings dir canonicalize failure or history.list failure makes the manual button silently do nothing (no notice, S9).
- L7 (user decision, 2026-12-13): «Corregir antes del PR (recomendado)» — fix R1-001, R1-002, R4-002, R3-001 and add tests R3-002/R3-003 in a new commit; R3-004 and R4-001 stay deferred.
- L8 Native review of 6116fa8 (2026-12-13, lineage review-97f525714f536940): CRITICAL R1-001 confirmed by refuter — parent-only canonical check accepted an outside stored path whose folder symlinks into recordings/. Correction 1cb0479 (65 diff lines, RED test first): the stored path's folder must equal recordings/ both lexically and canonically (recordings are flat). Targeted validator approved; authority burned. Remaining advisory R3-001 (manual size refresh raced the worker) fixed in 7234872 (refresh immediately only when nothing was queued; handle_cleanup_done refreshes after deletion); assess not due. Workspace 203 passed, 4 ignored; clippy clean.
- L9 Slice boundary: 5 commits, ~1860 authored lines (incl. tests and this doc) delivered as one PR because every commit is one reviewable unit of the same feature: a4529ef policy, 40d7819 deletion+UI, 6116fa8/1cb0479/7234872 review hardening. Deferred: R3-004/A4 (Path::exists per history row on the render thread), R4-001 (post-save usage work grows with history on the driver thread).
