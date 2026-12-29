# Instaladores y pruebas de pantalla en CI

Installers for Windows and Ubuntu, and CI jobs that drive Eco on a real screen, done one step per session.
Each step is its own branch and PR. Base material: `../lumen-explorer` (`windows-ui-check.yml`, `x11-dnd.yml`, `scripts/`).

## Specs

- S1. Installers: «si preferiría que tengamos un instalador», a wizard that shows «una ventana con los... con información y tú vas dando siguiente, siguiente, siguiente» and «pide la carpeta donde se va a instalar». Accepted proposal: Inno Setup, per user, no administrator, folder page with a default, optional desktop shortcut, Start menu shortcut, uninstall from Configuración → Aplicaciones, update by opening the new installer. Autostart stays off by default. The installer does not download the models (the window offers it).
- S2. Code signing (SignPath) is out of the plan: «si llega a tener gente o estrellas Es cuando me contemplaría solicitar el permiso para la firma, pero de momento no está en planes.»
- S3. Screen checks in CI «para Windows y claro también para Linux, para Ubuntu y WLAN» (read as Wayland; the user did not correct it), like Lumen: «ahí tú mismo puedes hacer las pruebas, manejar el puntero, dar clics, ver animaciones, revisar animaciones más bien». Run by hand (`workflow_dispatch`), with screenshots as artifacts that must be looked at.
- S4. Work in sections: «en esta sección no realizaremos todo, así que quiero que guardes el plan en Engram, en ODD, para que lo podamos ir realizando en secciones.»
- S5. Duplicated window buttons on Windows (windows-port T14): «observo que la ventana de windows tiene los botones de minimizar, maximizar y cerrar, es decir están duplicados por eco y por windows». Linux stays unchanged.

## Tasks

- [x] T1 (S5) Windows port and Vulkan on `main`: one set of window buttons on Windows, then PR and merge of `feat/windows-port` and `feat/vulkan` once CI passes. Route: inline. Commit: 06704af, f0d76e7, 57a117f; PRs #30 and #31 merged
- [x] T2 (S3) `windows-ui-check` workflow: open Eco, move the pointer, click, use the hotkey, tray and settings, full dictation with a virtual microphone (VB-CABLE) playing `es-muestra.wav`, screenshots and animation frames. Route: inline. Commit: d66cc16, b1fda7e
- [x] T3 (S3) `linux-ui-check` workflow: X11 (Xvfb) and Wayland (Sway); full dictation with a PipeWire virtual microphone playing `es-muestra.wav`. Route: inline. Commit: dd80231, 1ee1386
- [ ] T4 (S1) Inno Setup installer built in CI; CI installs, opens, updates and uninstalls it. Ship `vulkan-1.dll` and its license next to the exes, like the zip. Route: inline. Commit: —
- [ ] T5 (S1, S3) `.deb` for Ubuntu 24.04 with launcher and icon, built and tested in CI (start from Lumen's `build-deb.sh` / `test-deb.sh`). Route: inline. Commit: —
- [ ] T6 (S1) Release workflow: a tag publishes the installer, the zip and the `.deb` on GitHub Releases. Then the user tries the installer on the laptop with Defender on (the CI cannot reproduce Defender's reaction). Route: inline. Commit: —

## Known limits

- CI machines have no GPU (and no microphone, so a virtual one is installed): animations can be seen, not smoothness or Vulkan speed.
- A new workflow only accepts `workflow_dispatch` once its file is on `main`; before that, use a `check/*` branch with a temporary push trigger.
- The GNOME indicator needs the AppIndicator extension, so it may not be testable in CI.
- Lumen on Defender: the self-installing exe was flagged (`Bearfoos.A!ml`); the plain exe was not.

## Log

- L1. User (2026-12-29): «De acuerdo, suena bastante bien. Sin embargo, sobre lo de SyncPad, como sabes, en Lumen ya lo intentamos, pero nos piden más renombre [...] de momento no está en planes. Y si, me gustaría que tuviéramos un continuous integration para Windows y claro también para Linux, para Ubuntu y WLAN. En Lumen tenemos algo parecido, tú lo realizaste [...] si no contamos con un continuous integration así, quiero que lo tengamos».
- L2. User (2026-12-29): «Mira, me parece bien el plan, pero obviamente en esta sección no realizaremos todo, así que quiero que guardes el plan en Engram, en ODD, para que lo podamos ir realizando en secciones. Hazlo y de momento si arranca con el paso 1.» The proposal it answers included the merge to `main` when CI passes.
- L3. 2026-12-29: PR #30 (feat/windows-port) merged to `main` as a321c55, CI green. Window buttons fixed in 06704af. Checked on a windows-2025 runner (run 52574352117, temporary branch check/window-buttons): one set of buttons; drag, maximize, restore, double click, minimize, close to the tray, reopen and tab clicks work.
- Seen there: a right click on the bar shows no window menu on Windows (minor, pending); the ✕ stayed lit after reopening (fixed, not seen again on screen yet: check in T2).
- L4. For T2: the runner draws GPUI without extra DLLs when Eco is built without `vulkan`; opening `eco-gui.exe` a second time shows the window; coordinates come from `GetClientRect` + `ClientToScreen`; in PowerShell type the parameters (`[int]$x`), since a bare `-57` arrives as text. The script is `scripts/windows-ui-check/window-buttons.ps1` (since T2 it expects `target\release\eco-gui.exe`).
- L5. 2026-12-29: PR #31 (feat/vulkan) merged to `main`, CI green, native review review-55e956e2dd212e7d approved after one correction (57a117f): the zip did not open without `vulkan-1.dll`, and whisper.cpp ended the process when no Vulkan driver existed. The packaged zip on a clean runner without a GPU (run 52582346161) downloads the models (1.6 GB, fast enough for T2), transcribes `es-muestra.wav` on the CPU in 32.5 s and opens the window. That runner has a system `vulkan-1.dll`, so a PC without it was not reproduced.
- L6. Review follow-ups, not started: a damaged model (or a missing one without a GPU) is reported as a GPU problem and loaded twice (`load_or_use_cpu`, crates/app/src/main.rs); a build with both `cuda` and `vulkan` needs Vulkan to use the GPU; the Vulkan SDK download in CI has no retry.
- L7. 2026-12-29, T2: `windows-ui-check` passes its 35 checks on windows-2025 (run 52598214463, temporary branch check/windows-ui-2) and the screenshots were looked at: models downloaded from the window, settings, dictation with the global shortcut and with the button (96 % of the words: Whisper writes «sallón» for «sayón»), copy, history, tray icon and menu. The ✕ is not lit after reopening. A 19 s dictation takes about 37 s on the runner's CPU.
- It found a bug, fixed in d66cc16: «Iniciar con Windows» could be turned on but not off («Access is denied»), because the Run key was opened only for reading.
- L8. For T4: the screen scripts expect `target\release\eco-gui.exe` built without `vulkan`. While something records, Windows shows its own microphone icon and moves the others, so look for the tray icon before every click. A notice in the window moves the controls below it. The program is cached by the content of `crates/`, so a change that only touches the scripts skips the build.
- L9. User (2026-12-29): «seguimos con el paso 3 de los instaladores de Eco».
- L10. 2026-12-29, T3: `linux-ui-check` passes on ubuntu-24.04 (runs 52629008116 and, with the final scripts, 52632394281; temporary branch check/linux-ui; 10 min, 5 when the program is cached) and the screenshots were looked at. In X11 (Xvfb and XFCE's window manager) and in Wayland (Sway): settings, dictation with `eco toggle-dictado` and with the button (95 % of the words), copy, history, moving the window. X11 also covers the model download, maximize and close without a tray (it ends Eco); Wayland covers the tray icon, its menu over D-Bus and «Salir». Not covered: GNOME itself, and maximize and minimize in Wayland.
- Sway runs in a window of Xvfb (`WLR_BACKENDS=x11`), not headless: a headless one has no mouse. Eco gets no DISPLAY there, so it does use Wayland. The virtual microphone is a `pw-loopback` whose source has the plain class `Audio/Source`: cpal does not list `Audio/Source/Virtual`.
- The scripts also run on a PC in use: they have their own D-Bus, PipeWire, settings and history under `/tmp/eco-ui-check` (`ECO` chooses the program).
- L11. Seen in T3, not fixed: (a) in Wayland, a window reopened from the tray shows the ✕ lit until the pointer enters it; painting it from `hovered_control` instead of `.hover` was tried and does not help, because GPUI also reports that old pointer position to Eco. (b) With a window manager without `_GTK_FRAME_EXTENTS` (Openbox) Eco gets a second title bar; from their sources GNOME, KDE and XFCE have it, and XFCE's was checked. (c) The microphone list shows a PipeWire output whose name has no «sink», «output» or «monitor».
- L12. Native reviews of T3 approved (review-31a62de3a649f53b, review-fbd49144027d8748). The first one's warnings were fixed in 1ee1386. Left from the second: `drive.sh` does not check the exit status of `eco toggle-dictado`, so one that never ends is cut after 20 s without a failure.
