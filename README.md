# Eco

Dictado y transcripción **local** en español, escrito en Rust. Grabás con un atajo, hablás todo lo que
quieras (con las pausas que necesites) y obtenés el texto listo para copiar, sin mandar audio a ningún servidor.

> Estado: **Fase 1 en desarrollo** — modo Dictado. Plataforma inicial: Ubuntu (GNOME sobre Wayland, PipeWire).
> Los modos Entorno y Convertir vienen después. Windows 10/11 tiene soporte en desarrollo (ver [Windows](#windows)).

| Paso | Contenido | Estado |
|---|---|---|
| a | Workspace + captura de micrófono a WAV (`eco record`) | ✅ |
| b | Transcripción con whisper-rs + VAD (`eco transcribe`) | ✅ |
| c | IPC y `eco toggle-dictado` | ✅ |
| d | UI en GPUI (Grabando / Transcribiendo / Listo) | ✅ |
| e | Portapapeles, notificación, historial y ajustes | ✅ |

## Arquitectura

```
crates/
├── core      Lógica sin UI: máquina de estados del dictado, rutas, errores para el usuario
├── capture   Trait AudioSource + micrófono (cpal) + grabador WAV mono 16 kHz
├── dsp       Mezcla a mono, remuestreo (rubato) y medidor de nivel
├── transcribe Whisper (whisper-rs) + VAD Silero, descarga y verificación de modelos
├── ipc       Socket Unix (modo 0600), protocolo versionado y cliente/servidor de instancia única
├── history   Historial de dictados en SQLite (`history.sqlite3`), migraciones y texto editable
├── ui        Ventana GPUI (presentador, editor multilínea, estados de S7, ajustes)
└── app       Binario `eco` (CLI y ventana) + driver de dictado compartido con `eco serve`
```

Principios:

- **Lo específico del SO vive en su propio crate.** La captura se hace detrás del trait `AudioSource`. Más
  adelante se suman `capture-linux` (PipeWire, audio del sistema) y `capture-windows` (WASAPI loopback).
- **Se graba una sola vez, liviano.** Cada dictado se guarda como un único WAV mono, 16 kHz, 16 bits (PCM),
  que es exactamente lo que consume el transcriptor. El micrófono sigue capturando con su propia frecuencia y
  canales; el grabador mezcla a mono y remuestrea a 16 kHz en vivo mientras escribe. Un minuto ocupa ~1,9 MB
  (unos 115 MB por hora) en lugar de los ~23 MB por minuto (1,4 GB por hora) del formato anterior en estéreo
  48 kHz `f32`. Los audios viejos en otros formatos se siguen transcribiendo igual.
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
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

Estos mismos tres chequeos (formato, clippy y tests) corren en GitHub Actions en cada PR y en cada push a
`main`, sobre Ubuntu 24.04 (`.github/workflows/ci.yml`). Clippy y los tests corren también en Windows
(job «Windows (clippy, test)»; ver [Windows](#windows)). `--locked` hace fallar el build si `Cargo.lock` no
está al día, igual que en CI. Los tests que necesitan un micrófono real o los
modelos de Whisper descargados están marcados con `#[ignore]` y no corren ahí. La feature `cuda` tampoco se
prueba en CI: los runners no tienen GPU.

Con GPU NVIDIA (necesita `nvcc`; el VAD sigue en CPU):

```bash
cargo build --release -p eco --features cuda
```

Sin PipeWire se puede compilar con ALSA, que igual llega a PipeWire a través de `pipewire-alsa`:

```bash
cargo build -p eco --no-default-features
```

### GPU (opcional)

La compilación normal usa CPU. Hay dos formas de usar la GPU:

- **`cuda`**: GPU NVIDIA (necesita `nvidia-cuda-toolkit`).
- **`vulkan`**: cualquier GPU con Vulkan, incluidas las integradas (necesita el SDK de Vulkan). Es la
  que trae el zip de Windows; en Ubuntu no se probó.

```bash
cargo build --release -p eco --features cuda
```

En esas compilaciones la ventana muestra **Ajustes → Aceleración**:

- **Automática** (por defecto): intenta la GPU y, si no puede inicializarla, sigue en CPU mostrando
  el aviso «No se pudo iniciar la GPU; se usa la CPU.».
- **CPU**: siempre CPU.
- **GPU**: solo GPU; si el modelo o el driver fallan, el error se muestra en español.

Cambiar la aceleración descarga el modelo de memoria y lo vuelve a cargar en segundo plano, sin
bloquear la ventana. Sin `cuda` ni `vulkan` la fila no aparece y el modelo corre en CPU.

## Uso (ventana)

```bash
eco                              # inicia Eco (igual que `eco ui`)
eco ui
```

Eco arranca **sin ventana**: solo aparece el icono en la barra superior (ver
[Indicador en la barra superior](#indicador-en-la-barra-superior)). La ventana se abre desde el menú
del icono (**Ver transcripción**, **Historial** o **Ajustes**) o con **doble clic** sobre el icono, y
se **oculta al cerrarla con la ✕** de su barra superior interna (o Alt+F4):
Eco sigue en la barra y el atajo sigue funcionando. **Salir** en el menú lo cierra por completo.

La ventana tiene un estilo de **cristal**: tarjetas translúcidas con bordes finos sobre un fondo
suave con los colores del logo (verde neón a cian). El fondo lo dibuja Eco mismo, ya difuminado,
porque GPUI no desenfoca lo que queda detrás de un panel. En la barra superior están las pestañas
**Dictar**, **Historial** y **Ajustes**; se ve una sola a la vez. **Historial** y **Ajustes** solo se
pueden elegir en reposo o con el texto listo, y al empezar a grabar la ventana vuelve a **Dictar**.

La pestaña **Dictar** muestra una tarjeta con el estado, un botón redondo grande para grabar, el
cronómetro, el medidor (o la barra de progreso) y los ajustes en uso, cada uno con su nombre
(«Idioma: Español», «Aceleración: GPU» en compilaciones con GPU y «Copia automática» si está
activada):

- **Listo**: el botón dice **Grabar** (también arranca con el atajo o `eco toggle-dictado`).
- **Grabando**: punto rojo, el botón se pone rojo y dice **Detener**, cronómetro `mm:ss` y medidor de
  nivel del micrófono: cada barra es una lectura reciente (la más nueva a la derecha) y la escala
  cubre la voz, de -50 dB a -6 dB, así que hablar bajo y alto se distingue. La grabación nunca se corta por silencio.
- **Cronómetro**: mientras se graba marca la duración de la grabación en curso, sin leyenda. Al
  terminar queda con la duración del último dictado y la leyenda **Último dictado**, para que se
  sepa de dónde sale ese número (sigue ahí al cerrar y volver a abrir la ventana, incluso con el
  proceso en la bandeja); sin ningún dictado todavía no hay cronómetro.
- **Transcribiendo**: barra de progreso con porcentaje; la ventana sigue respondiendo.
- **Listo ✓**: aparece debajo la tarjeta **Transcripción** con **Copiar**. Es un editor multilínea
  para corregir el texto (teclas, Enter, Retroceso/Supr, flechas, Inicio/Fin y Ctrl+V); un clic
  dentro del texto coloca el cursor ahí y lo que se escribe aparece en el acto, y el texto se
  ajusta al ancho de la tarjeta (y del modal de **Ver**) tanto con foco como sin él. Lo editado
  es lo que copia el botón y queda guardado en el historial.
- **Copiar** deja el texto en el portapapeles (funciona en Wayland con `wayland-data-control`) y el
  botón cambia su texto por un check que aparece con una animación corta y vuelve a **Copiar** a
  los ~1,5 s.
- **Notificación**: al terminar aparece «Transcripción lista» con una acción **Copiar**, útil si la
  ventana está tapada o en otra pantalla del escritorio.
- **Historial**: lista de dictados (fecha, duración, audio y texto) con **Ver** y **Copiar** (la fila
  copiada muestra el check animado durante ~1,5 s). **Ver**
  abre un modal con el texto completo para corregirlo y **Copiar**; al copiar o **Cerrar**, si el
  texto cambió se guarda en su entrada y la fila muestra la marca «editado». Si el WAV ya no existe,
  la fila muestra «sin audio» y el texto se conserva.
- **Limpieza del historial**: en **Historial**, **Borrar historial…** abre un modal sobre la lista
  para elegir el rango: «más de 1 día», «más de 7 días», «más de 30 días» o «Todo» (mismo criterio de
  días calendario que los audios: el 13, «más de 1 día» borra el 12 y anteriores y conserva el 13).
  El rango solo se elige; el botón de confirmación dice cuántas entradas borraría («Borrar 1
  entrada», «Borrar N entradas», y con 0 «Nada que borrar», deshabilitado) y no se borra nada hasta
  pulsarlo. **Cancelar**, un clic fuera del modal o cambiar de pestaña lo cierran sin tocar el
  historial. Al borrar una entrada se borra también su WAV con las mismas reglas: solo archivos
  dentro de `recordings/` y sin seguir enlaces; un archivo guardado fuera de esa carpeta se conserva,
  pero la entrada se borra igual. En **Ajustes**, «Conservar historial» ofrece
  «1 día», «7 días», «30 días» o «Nunca» (predeterminado: el historial no se limpia solo; un
  `settings.json` viejo sin ese campo usa «Nunca»). La limpieza automática corre al arrancar y
  después de cada dictado guardado; nunca borra la entrada ni el audio de un dictado en curso o en
  transcripción, una fecha ilegible no se borra por antigüedad (sí con «Todo»), y un fallo se
  registra con `tracing` y, en las acciones manuales, muestra un aviso en español sin detener Eco.
  Después de borrar, la lista y «Audios: N» se actualizan.
- **Ajustes**: tres tarjetas, **Dictado**, **Almacenamiento** y **Rendimiento** (esta última solo en
  compilaciones con GPU), con las opciones como botones segmentados. «Copiar automáticamente al terminar» es un
  interruptor (apagado por defecto). **Micrófono** es una **lista desplegable**: el campo cerrado
  muestra el dispositivo en uso («Predeterminado del sistema», el nombre elegido o «(no disponible)»
  si ya no está conectado) y al hacer clic se abre la lista de entradas (se filtran las salidas y
  monitores de PipeWire) con la elegida marcada; elegir una la aplica y cierra la lista, un segundo
  clic en el propio campo también la cierra (alterna abrir y cerrar), y un clic fuera la cierra.
  Las demás filas siguen segmentadas: «Idioma: Español / Inglés /
  Automático» (por defecto, Español), «Conservar audios: 1 día / 7 días / 30 días / Nunca» (por
  defecto, «1 día»), «Borrar audios ahora» con el espacio que ocupan, y, en compilaciones con GPU,
  «Aceleración: Automática / CPU / GPU». Si el micrófono elegido está desconectado, la tarjeta avisa
  que se usará el del sistema.
- **Idioma**: forzar un idioma hace que Whisper escriba (o traduzca) todo en ese idioma. Para un
  dictado que mezcla español e inglés usá **Automático**: Whisper detecta el idioma de cada tramo
  de hasta 25 s. El cambio aplica desde la próxima transcripción, sin recargar el modelo.
- **Cargando modelo…** si transcribís antes de que termine la carga en segundo plano.
- Si faltan los modelos, ofrece **Descargar modelos** con barra de progreso y verificación SHA-256.
- Los errores (sin micrófono, sin modelo, permiso denegado, disco lleno) se muestran en español con
  una forma de reintentar o descargar.

La ventana es la instancia única: escucha en el mismo socket que `eco serve` y `eco toggle-dictado`
la abre si no hay ninguna. `eco serve` sigue disponible como alternativa headless. Con el dictado
corriendo solo en la barra superior, el texto se revisa abriendo **Ver transcripción** desde el menú
del indicador.

## Indicador en la barra superior

Eco vive en la barra superior de GNOME con el logo en neón; la ventana queda para revisar el texto,
el historial y los ajustes. El indicador necesita la extensión **ubuntu-appindicators**
(AppIndicator) de GNOME Shell habilitada (Ubuntu la trae activada). Sin ella el icono no aparece y
Eco abre la ventana para que no quede invisible.

El icono sigue el estado del dictado:

| Estado | Icono |
|---|---|
| En reposo | glifo gris (`#c9ccd1`) |
| Grabando (o reconectando el micrófono) | glifo rojo (`#ff3b4e`) con un punto |
| Esperando el modelo / transcribiendo | micrófono completo en cian (`#3ee8ff`, el extremo cian del logo) con ondas de sonido que salen a los dos lados (cuatro fotogramas cada 150 ms); se ve al menos 1,2 s aunque la transcripción termine antes (el texto no espera) |
| Transcripción lista | check verde durante ~3 s y después vuelve al reposo |
| Error | glifo rojo, sin punto |

Menú (un clic izquierdo sobre el icono abre el menú; así funciona la extensión, el clic simple no
puede grabar):

- **Grabar** / **Detener**: primer ítem, la etiqueta sigue el estado. Queda deshabilitado mientras
  transcribe (el dictado anterior todavía se está procesando).
- **Ver transcripción**: abre la ventana en **Dictar**, con la transcripción (deshabilitado si no hay texto).
- **Copiar**: copia la transcripción (deshabilitado si no hay texto).
- **Historial** y **Ajustes**: abren la ventana en esa pestaña.
- **Salir**: cierra Eco por completo.

Además, **doble clic** (Activate) abre la ventana en la pestaña que tenía seleccionada; el **clic
central** no hace nada. El atajo (`eco toggle-dictado`) graba y detiene sin abrir la ventana.

### Ventana

- Al arrancar solo se ve el icono: la ventana no se abre hasta que la pedís desde el menú.
- No tiene barra de título del sistema (GNOME en Wayland no la dibuja): Eco dibuja su propia
  **barra superior interna**, del ancho de la ventana y pegada al borde de arriba, con el logo y «Eco
  dictado local» a la izquierda, las pestañas en el centro y tres botones a la derecha: **minimizar**
  (una línea baja, como en las demás ventanas de Wayland), **maximizar/restaurar** (un cuadrado, o
  dos cuadros si la ventana ya está maximizada) y **cerrar** (una X del mismo tamaño que el cuadrado,
  que se pone roja al pasar el mouse). Los tres iconos son formas dibujadas, no glifos de fuente, así
  que no dependen de la tipografía del sistema.
- Se arrastra desde cualquier punto de esa barra fuera de las pestañas y los tres botones, y con el
  botón derecho sobre ella se abre el menú de ventana del escritorio.
- Al cerrarla con la **✕** (o Alt+F4) solo se oculta. Eco sigue vivo en la barra, el atajo sigue funcionando y
  el próximo dictado se graba igual; para volver a verla usá el menú del icono, que la abre en la
  pestaña que elijas (Dictar, Historial o Ajustes) con el texto y el estado actual.
- **Salir** en el menú (o `eco-ipc/1 quit` por el socket) termina Eco por completo: cierra la
  grabación abierta, guarda lo grabado y apaga el indicador.
- La ventana declara `app_id = "eco"` para que GNOME la asocie al lanzador `eco.desktop`
  (`eco install-desktop`). Si la extensión de indicadores no está habilitada, Eco abre la ventana al
  arrancar en lugar de quedar sin ninguna forma visible de usarlo.

## Uso (CLI)

```bash
eco devices                      # lista micrófonos (* = predeterminado) con su id
eco record                       # graba hasta Ctrl+C en ~/.local/share/eco/recordings/
eco record -o prueba.wav         # a un archivo concreto
eco record -d '<id>'             # con un micrófono concreto
RUST_LOG=eco=debug,eco_capture=debug eco record   # con logs detallados
```

Mientras graba, muestra el cronómetro, un medidor de nivel y el estado del micrófono.

### Lanzador e icono del escritorio

```bash
# No hace falta sudo: escribe solo en tu carpeta de usuario.
eco install-desktop              # agrega Eco al menú de aplicaciones con su logo
```

Crea las carpetas que falten y escribe dos archivos (respeta `$XDG_DATA_HOME`;
si no está definido usa `~/.local/share`):

| Archivo | Contenido |
|---|---|
| `applications/eco.desktop` | lanzador: `Name=Eco`, `Exec=<ruta absoluta del ejecutable>`, `Icon=eco`, `StartupWMClass=eco`, `Categories=Utility;` |
| `icons/hicolor/scalable/apps/eco.svg` | el logo en neón (va embebido en el binario) |

Así el menú de aplicaciones, el Dock y la lista de ventanas muestran el logo de Eco en lugar del
icono genérico. `StartupWMClass=eco` coincide con el `app_id` de la ventana, que es lo que GNOME usa
para agrupar una ventana con su lanzador. Volver a ejecutar el comando reescribe **solo esos dos
archivos**; no toca nada más de `$XDG_DATA_HOME`. Si movés el binario, corré `eco install-desktop`
otra vez para actualizar la ruta.

### Modelos y transcripción

```bash
eco models download              # Whisper large-v3-turbo (~1,6 GB) + Silero VAD, con checksum SHA-256
eco models status                # qué modelos están instalados
eco transcribe dictado.wav       # imprime el texto en español por stdout (siempre en español)
eco transcribe --cpu dictado.wav # lo mismo, en CPU aunque la compilación tenga GPU
```

La descarga se escribe primero en un archivo `.part` y solo se renombra si el tamaño y el SHA-256
coinciden, así que una descarga cortada o corrupta nunca se usa. Antes de transcribir, el VAD (Silero)
descarta los silencios: las pausas largas no generan texto inventado. `eco transcribe` usa español;
la ventana usa el idioma elegido en **Ajustes → Idioma**.

Test de integración (usa los modelos reales y un fragmento de dominio público de LibriVox):

```bash
cargo test -p eco-transcribe --release -- --ignored
```

### Dictado por atajo (IPC)

La ventana (`eco` / `eco ui`) y `eco serve` comparten el mismo driver de dictado y el mismo socket
`$XDG_RUNTIME_DIR/eco.sock` (solo tu usuario, permisos `0600`). `eco toggle-dictado` manda el comando a
la instancia en ejecución; si no hay ninguna, **inicia Eco desacoplado** (con el icono en la barra; sin la extensión AppIndicator, con la ventana) y espera hasta 5 s a que
escuche. El primer *toggle* empieza a grabar, el segundo detiene y transcribe en segundo plano.

```bash
eco                              # inicia Eco con el icono en la barra (lo normal para el atajo)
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

Primero mirá si ya tenés atajos personalizados, porque el primer `set` reemplaza la lista completa:

```bash
gsettings get org.gnome.settings-daemon.plugins.media-keys custom-keybindings
```

Si devuelve `@as []`, usá la lista de abajo tal cual; si devuelve rutas (por ejemplo `custom0`),
agregalas dentro de los corchetes junto a la de Eco para no perderlas. Pegá los comandos de a uno:

```bash
# Lista de atajos (sumá tus rutas existentes si las hay):
gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings "['/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/']"
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/ name 'Eco: dictado'
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/ command '/home/TU_USUARIO/.local/bin/eco toggle-dictado'
# En Ubuntu Super+D ya oculta las ventanas; Super+Shift+D suele estar libre:
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/eco/ binding '<Super><Shift>d'
```

El `command` tiene que ser la ruta absoluta al binario (por ejemplo
`/ruta/al/repo/target/release/eco toggle-dictado`).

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

## Historial, ajustes y notificación

- El historial vive en `~/.local/share/eco/history.sqlite3` (SQLite con tabla `schema_version`, legible solo por tu usuario: permisos `0600`). Cada
  dictado guarda fecha, duración, ruta del WAV y el texto; las correcciones del editor se escriben de
  vuelta en la misma entrada (sin duplicarla). La lista muestra lo más reciente primero.
- Los ajustes viven en `~/.config/eco/settings.json` (JSON). Si el archivo falta se usan los valores
  predeterminados; si está corrupto, Eco avisa en la ventana y sigue con los predeterminados en vez de
  fallar. Un archivo viejo sin «Conservar audios» usa «1 día».
- **Limpieza de audios**: Eco borra solo los WAV referenciados por el historial y que estén dentro
  de la carpeta de grabaciones. Con «Conservar
  audios» en «1 día» (el valor predeterminado), al arrancar y después de cada dictado se borran los
  audios grabados antes de hoy; «7 días» y «30 días» usan esa antigüedad, y «Nunca» desactiva la
  limpieza automática. El botón **Borrar audios ahora** borra todos los audios borrables sin importar
  la antigüedad y muestra «Audios: 381 MB» con el espacio que ocupan antes de borrarlos.
  **Nunca** se borra el audio de un dictado sin texto ni el de una grabación o transcripción en
  curso, y los archivos que no estén referenciados por el historial (por ejemplo los de
  `eco record`) no se tocan. Borrar el audio no borra la entrada ni su texto: la fila queda como
  «sin audio» (sin migrar la base). Un archivo que no se puede borrar (permisos, ya inexistente) se
  registra con `tracing` y no detiene Eco; el botón manual muestra un aviso en español si algo falló.
- La notificación usa el demonio de notificaciones del escritorio (GNOME lo trae). Sin demonio, la
  transcripción funciona igual y solo queda un aviso en `serve.log`.
- El portapapeles y las notificaciones están detrás de dos traits pequeños (`platform::Clipboard` y
  `platform::Notifier`) para que el futuro port a Windows agregue su implementación sin tocar el
  presentador ni el driver (S17).

## Checklist de aceptación (S19)

Probalo a mano, en orden:

1. Con la ventana abierta, pulsá tu atajo (`eco toggle-dictado`): aparece «Grabando» con cronómetro y
   medidor.
2. Hablá unos 2 minutos **con pausas largas**; el cronómetro sigue y la grabación nunca se detiene.
3. Volvé a pulsar el atajo: pasa a «Transcribiendo» con porcentaje y, en segundos, a «Listo» con el
   check y la notificación «Transcripción lista».
4. Abrí **Ver transcripción**, corregí una palabra y pulsá **Copiar**: el botón muestra el check animado y el
   texto corregido queda en el portapapeles.
5. Abrí **Historial**: el dictado aparece primero, con fecha, duración y el texto corregido; **Ver** lo
   abre en un modal (corregilo y cerrá: la fila dice «editado») y **Copiar** lo copia. **Borrar
   historial…** abre el modal de limpieza: elegí un rango y comprobá el número de entradas que
   anuncia; **Cancelar** no borra nada.
6. Abrí **Ajustes**, activá «Copiar automáticamente al terminar», abrí la lista desplegable de
   **Micrófono**, elegí otro dispositivo (la lista se cierra y el campo muestra el elegido) y repetí
   un dictado corto: el texto queda copiado sin pulsar nada.
7. En una compilación con GPU, cambiá **Aceleración** a CPU/GPU y comprobá que el modelo se recarga
   en segundo plano sin congelar la ventana.

## Windows

Eco también corre en Windows 10/11 (x86_64). Lo que cambia respecto de Linux:

- **GPU con Vulkan**: el zip transcribe en la GPU, también en las integradas, y si no encuentra una
  compatible sigue en CPU con un aviso (ver [GPU](#gpu-opcional)). En una Radeon integrada (Ryzen 7
  5700U) un dictado de 22 s tarda unos 8 s, contra 29 s en CPU.

- **Atajo global**: Eco registra su propio atajo, **Ctrl+Alt+Espacio** por defecto, y se cambia en
  **Ajustes**. No hace falta configurar nada en el sistema.
- **Icono en el área de notificación** (junto al reloj): los mismos estados y el mismo menú que en
  Linux. El clic izquierdo abre la ventana y el derecho, el menú.
- **Notificación**: Windows no permite el botón «Copiar» en la notificación; el texto se copia solo
  (si la copia automática está activada) o con «Copiar» en la ventana o en el menú del icono.
- **Canal de control**: `eco toggle-dictado` habla con la instancia por un *named pipe* local del
  usuario (`\\.\pipe\eco-…`) en lugar del socket Unix.
- **Abrirlo de nuevo muestra la ventana**: si Eco ya está en la bandeja, volver a abrir `eco-gui.exe`
  (o `eco.exe` sin subcomando) le pide a la instancia que muestre su ventana y termina.
- **Iniciar con Windows**: el interruptor de **Ajustes** agrega o quita el valor `Eco` en
  `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, que abre `eco-gui.exe` (de la misma carpeta) oculto
  en la bandeja al iniciar sesión. Si movés la carpeta, apagalo y volvé a prenderlo.
- `eco install-desktop` no existe en Windows.

### Descargar el ejecutable

El job **Windows package (eco.zip)** de GitHub Actions arma `eco-windows-x86_64.zip` en cada push a
`main`, y en una rama al lanzarlo a mano (Actions → CI → *Run workflow*, o
`gh workflow run ci.yml --ref <rama>`). El zip queda como artefacto de la corrida durante 30 días y trae:

- `eco-gui.exe`: la ventana, sin consola. Es el que se abre con doble clic o se ancla al menú Inicio.
- `eco.exe`: la línea de comandos (`eco models download`, `eco transcribe`, `eco toggle-dictado`…).

Descomprimilo en una carpeta tuya, por ejemplo `%LOCALAPPDATA%\Programs\Eco`. La primera vez,
descargá los modelos con `eco.exe models download` (unos 1,6 GB). No hay
instalador: para que arranque con Windows, usá el interruptor **Iniciar con Windows** de Ajustes. Como el ejecutable no está firmado, SmartScreen puede avisar al abrirlo la primera vez
(«Más información» → «Ejecutar de todas formas»).

El zip trae `vulkan-1.dll` (de LunarG, con su licencia), así que Eco abre también en una PC sin GPU compatible; dejalo en la misma carpeta que los `.exe`. Hace falta una CPU con **AVX2** (Intel desde 2013, AMD desde 2015, salvo algunos modelos básicos).

### Compilar en Windows

Hace falta Rust (rustup), **Visual Studio Build Tools** con «Desarrollo para el escritorio con C++»,
**CMake** y **LLVM** (para `libclang`):

```powershell
winget install Rustlang.Rustup Kitware.CMake LLVM.LLVM
winget install Microsoft.VisualStudio.2022.BuildTools --override "--add Microsoft.VisualStudio.Workload.VCTools --includeRecommended --passive"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
# Sin estos flags whisper.cpp se compila sin optimizar y transcribe muy lento.
# Si ya habías compilado sin ellos, corré antes: cargo clean --release -p whisper-rs-sys
$env:CMAKE_C_FLAGS_RELEASE = "/MD /O2 /Ob2 /DNDEBUG"
$env:CMAKE_CXX_FLAGS_RELEASE = "/MD /O2 /Ob2 /DNDEBUG /EHsc /utf-8"
cargo build --release -p eco
```

Para usar la GPU, instalá el [SDK de Vulkan](https://vulkan.lunarg.com/sdk/home) **1.4.341.1** (con el
1.4.370 whisper.cpp no compila), usá una carpeta de compilación con ruta corta y agregá la feature:

```powershell
$env:CARGO_TARGET_DIR = "C:\t"
cargo build --release -p eco --features vulkan
```

Los ejecutables quedan en `target\release\` (o en `C:\t\release\`) (`eco.exe` y `eco-gui.exe`). Así whisper.cpp se optimiza
para la CPU de esa máquina; si vas a llevar el ejecutable a otra, corré `cargo clean --release -p whisper-rs-sys`
(Cargo no detecta el cambio de esta variable) y compilá con `$env:GGML_NATIVE = "OFF"`.

## Datos

En Windows los datos (grabaciones, modelos, historial y registro) están en `%LOCALAPPDATA%\eco\data\`,
que no viaja con un perfil itinerante; los ajustes, en `%APPDATA%\eco\config\settings.json`. El canal de
control es un *named pipe* en lugar del socket.

| Qué | Dónde |
|---|---|
| Grabaciones | `~/.local/share/eco/recordings/` |
| Modelos | `~/.local/share/eco/models/` (se descargan; nunca se suben al repo) |
| Historial | `~/.local/share/eco/history.sqlite3` (permisos `0600`) |
| Ajustes | `~/.config/eco/settings.json` |
| Socket IPC | `$XDG_RUNTIME_DIR/eco.sock` (permisos `0600`) |
| Registro de la instancia lanzada por el atajo | `~/.local/share/eco/serve.log` |
| Lanzador e icono (`eco install-desktop`) | `~/.local/share/applications/eco.desktop`, `~/.local/share/icons/hicolor/scalable/apps/eco.svg` |

## Licencia

## Problemas comunes

- **`pkg-config` de Homebrew**: si `which pkg-config` apunta a `/home/linuxbrew/...`, las librerías de
  apt no se ven; compilá con `export PKG_CONFIG=/usr/bin/pkg-config` (en Bash y en Fish:
  `set -x PKG_CONFIG /usr/bin/pkg-config`).
- **El repo no compila con otro Rust**: `rust-toolchain.toml` fija 1.100.1; si ves errores de la
  biblioteca estándar, corré `rustup show` y dejá que rustup instale el toolchain del repo.
- **No aparece la notificación**: revisá que el demonio de notificaciones del escritorio esté activo
  (en GNOME, `gnome-shell` lo provee) y mirá `~/.local/share/eco/serve.log`.
- **Copiar no funciona en Wayland**: es necesario el protocolo `wlr-data-control`, que GNOME y KDE
  ofrecen; la feature `wayland-data-control` de `arboard` ya viene activada en el repo.
- **No aparece el icono en la barra superior**: habilitá la extensión **ubuntu-appindicators**
  (AppIndicator) de GNOME Shell (`gnome-extensions enable ubuntu-appindicators@ubuntu.com`) y volvé
  a abrir Eco. Sin ella Eco abre la ventana al arrancar, para que no quede invisible.
- **No aparece la GPU en Ajustes**: compilaste sin `--features cuda` ni `--features vulkan`; el binario normal es solo CPU.

## Licencia

Doble licencia, a elección: [MIT](LICENSE-MIT) o [Apache-2.0](LICENSE-APACHE).
