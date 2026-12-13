# Eco

Dictado y transcripción **local** en español, escrito en Rust. Grabás con un atajo, hablás todo lo que
quieras (con las pausas que necesites) y obtenés el texto listo para copiar, sin mandar audio a ningún servidor.

> Estado: **Fase 1 en desarrollo** — modo Dictado. Plataforma inicial: Ubuntu (GNOME sobre Wayland, PipeWire).
> Los modos Entorno y Convertir, y el soporte de Windows, vienen después.

| Paso | Contenido | Estado |
|---|---|---|
| a | Workspace + captura de micrófono a WAV (`eco record`) | ✅ |
| b | Transcripción con whisper-rs + VAD (`eco transcribe`) | ✅ |
| c | IPC y `eco toggle-dictado` | ✅ |
| d | UI en GPUI (Grabando / Transcribiendo / Listo) | ✅ |
| e | Portapapeles, notificación, historial y ajustes | ⏳ |

## Arquitectura

```
crates/
├── core      Lógica sin UI: máquina de estados del dictado, rutas, errores para el usuario
├── capture   Trait AudioSource + micrófono (cpal) + grabador WAV sin pérdida
├── dsp       Mezcla a mono, remuestreo (rubato) y medidor de nivel
├── transcribe Whisper (whisper-rs) + VAD Silero, descarga y verificación de modelos
├── ipc       Socket Unix (modo 0600), protocolo versionado y cliente/servidor de instancia única
├── ui        Ventana GPUI (presentador, editor multilínea, estados de S7)
└── app       Binario `eco` (CLI y ventana) + driver de dictado compartido con `eco serve`
```

Principios:

- **Lo específico del SO vive en su propio crate.** La captura se hace detrás del trait `AudioSource`. Más
  adelante se suman `capture-linux` (PipeWire, audio del sistema) y `capture-windows` (WASAPI loopback).
- **Se graba una sola vez, sin pérdida.** Cada dictado es un único WAV en `f32`, a la frecuencia y la cantidad
  de canales nativas del micrófono. La copia a 16 kHz mono que necesita Whisper se calcula en memoria al
  transcribir; no se guarda un segundo archivo.
- **La grabación nunca se corta sola.** Empieza y termina solo cuando vos lo indicás. El silencio no la detiene.
- **Si se pierde el micrófono, se recupera solo.** Cuando el micrófono se desconecta o cambia el dispositivo
  por defecto, Eco reintenta cada 500 ms y sigue escribiendo en el *mismo* archivo. Si el dispositivo vuelve con
  otra frecuencia, el audio se convierte al formato de la sesión. Lo ya grabado no se pierde, y el encabezado
  del WAV se actualiza cada segundo para que el archivo se pueda reproducir aun si la app se cierra de golpe.

## Dependencias del sistema (Ubuntu)

```bash
sudo apt install -y build-essential pkg-config cmake clang libclang-dev \
  libasound2-dev libpipewire-0.3-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev libx11-xcb-dev \
  libfontconfig-dev libfreetype-dev libssl-dev
# Opcional, para transcribir en GPU NVIDIA (feature `cuda`):
sudo apt install -y nvidia-cuda-toolkit
```

El repo fija **Rust 1.100.1** en `rust-toolchain.toml` (rustup lo instala solo la primera vez): <https://rustup.rs>.
gpui 0.3.0 usa APIs de la biblioteca estándar que todavía no están en 1.99, por eso el pin.

> **Homebrew en Linux:** si `which pkg-config` apunta a `/home/linuxbrew/...`, ese `pkg-config` no ve las
> librerías de apt. Compilá con `export PKG_CONFIG=/usr/bin/pkg-config`.

## Compilar y probar

```bash
cargo build
cargo clippy --all-targets -- -D warnings
cargo test
```

Con GPU NVIDIA (necesita `nvcc`; el VAD sigue en CPU):

```bash
cargo build --release -p eco --features cuda
```

Sin PipeWire se puede compilar con ALSA, que igual llega a PipeWire a través de `pipewire-alsa`:

```bash
cargo build -p eco --no-default-features
```

## Uso (ventana)

```bash
eco                              # abre la ventana de dictado (igual que `eco ui`)
eco ui
```

La ventana muestra:

- **Listo**: botón **Grabar** (también arranca con el atajo o `eco toggle-dictado`).
- **Grabando**: punto rojo, cronómetro `mm:ss`, medidor de nivel del micrófono y botón **Detener**.
  La grabación nunca se corta por silencio.
- **Transcribiendo**: barra de progreso con porcentaje; la ventana sigue respondiendo.
- **Listo ✓**: check, **Ver transcripción** y **Copiar**. El panel de transcripción es un editor
  multilínea para corregir el texto (teclas, Enter, Retroceso/Supr, flechas, Inicio/Fin y Ctrl+V);
  lo editado es lo que copia el botón.
- **Cargando modelo…** si transcribís antes de que termine la carga en segundo plano.
- Si faltan los modelos, ofrece **Descargar modelos** con barra de progreso y verificación SHA-256.
- Los errores (sin micrófono, sin modelo, permiso denegado, disco lleno) se muestran en español con
  una forma de reintentar o descargar.

La ventana es la instancia única: escucha en el mismo socket que `eco serve` y `eco toggle-dictado`
la abre si no hay ninguna. `eco serve` sigue disponible como alternativa headless.

## Uso (CLI)

```bash
eco devices                      # lista micrófonos (* = predeterminado) con su id
eco record                       # graba hasta Ctrl+C en ~/.local/share/eco/recordings/
eco record -o prueba.wav         # a un archivo concreto
eco record -d '<id>'             # con un micrófono concreto
RUST_LOG=eco=debug,eco_capture=debug eco record   # con logs detallados
```

Mientras graba, muestra el cronómetro, un medidor de nivel y el estado del micrófono.

### Modelos y transcripción

```bash
eco models download              # Whisper large-v3-turbo (~1,6 GB) + Silero VAD, con checksum SHA-256
eco models status                # qué modelos están instalados
eco transcribe dictado.wav       # imprime el texto en español por stdout
```

La descarga se escribe primero en un archivo `.part` y solo se renombra si el tamaño y el SHA-256
coinciden, así que una descarga cortada o corrupta nunca se usa. Antes de transcribir, el VAD (Silero)
descarta los silencios: las pausas largas no generan texto inventado. El idioma está fijo en español.

Test de integración (usa los modelos reales y un fragmento de dominio público de LibriVox):

```bash
cargo test -p eco-transcribe --release -- --ignored
```

### Dictado por atajo (IPC)

La ventana (`eco` / `eco ui`) y `eco serve` comparten el mismo driver de dictado y el mismo socket
`$XDG_RUNTIME_DIR/eco.sock` (solo tu usuario, permisos `0600`). `eco toggle-dictado` manda el comando a
la instancia en ejecución; si no hay ninguna, **abre la ventana desacoplada** y espera hasta 5 s a que
escuche. El primer *toggle* empieza a grabar, el segundo detiene y transcribe en segundo plano.

```bash
eco                              # abre la ventana (lo normal para el atajo)
eco serve                        # alternativa headless, sin ventana
eco toggle-dictado              # empieza o termina un dictado en la instancia viva
```

Con `eco serve`, el texto sale por la salida estándar (o por `~/.local/share/eco/serve.log` si lo
arrancó el atajo) y los cambios de estado van al registro. Con la ventana, el texto aparece en
**Ver transcripción**.

Si una instancia anterior quedó colgada, el socket huérfano se reemplaza al arrancar; si hay una
instancia viva, la segunda no se adueña del socket. Enviar `quit` por el socket detiene la instancia,
guarda una grabación abierta y borra el socket; en la ventana además la cierra.

Atajo personalizado en GNOME (Ajustes → Teclado → Atajos personalizados → +), con comandos de una sola
línea para que zsh no parta el pegado:

```bash
# Comando del atajo (elige la ruta real de tu binario):
gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings "['/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/']"
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/ name 'Eco: dictado'
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/ command '/home/TU_USUARIO/.local/bin/eco toggle-dictado'
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/ binding '<Super>d'
```

Pulsá el atajo, hablá con las pausas que quieras (la grabación nunca se corta sola) y volvé a pulsarlo:
el texto aparece en la ventana. Si usás `eco serve`, queda en `~/.local/share/eco/serve.log` cuando la
instancia se lanzó sola, o en la terminal donde corre. La ventana muestra el estado y permite corregir
y copiar el texto.

### Prueba manual de reconexión

1. `eco record -o reconexion.wav`
2. Desenchufá el micrófono USB (o cambiá la entrada predeterminada en Ajustes → Sonido). El estado pasa a
   «micrófono perdido, reconectando…».
3. Volvé a enchufarlo: el estado pasa a «reconectado: …» y el cronómetro nunca se detuvo.
4. Ctrl+C y reproducí el archivo con `pw-play reconexion.wav`: está todo, incluido lo grabado antes de la
   desconexión.

## Datos

| Qué | Dónde |
|---|---|
| Grabaciones | `~/.local/share/eco/recordings/` |
| Modelos | `~/.local/share/eco/models/` (se descargan; nunca se suben al repo) |
| Historial | `~/.local/share/eco/history.sqlite3` |
| Ajustes | `~/.config/eco/settings.json` |
| Socket IPC | `$XDG_RUNTIME_DIR/eco.sock` (permisos `0600`) |
| Registro de la instancia lanzada por el atajo | `~/.local/share/eco/serve.log` |

## Licencia

Doble licencia, a elección: [MIT](LICENSE-MIT) o [Apache-2.0](LICENSE-APACHE).
