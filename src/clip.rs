//! ⌘C / ⌘X / ⌘V leyendo el portapapeles de macOS directamente.
//!
//! egui solo sabe pegar texto o una imagen (y para saberlo la decodifica entera). Pero una
//! foto que llega del iPhone por Continuity, igual que un archivo copiado en Finder, no trae
//! ni texto ni imagen: trae la *ruta de un archivo*, y con egui el ⌘V se perdía. Aquí se pega
//! esa ruta como hacen Terminal o Warp (Claude Code la reconoce y adjunta la imagen); de una
//! imagen suelta solo se pregunta si la hay, nunca se lee.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use egui::{self, Key};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{class, msg_send};
use objc2_foundation::NSString;

enum Clip {
    Text(String),
    Image,
    Empty,
}

impl Clip {
    fn event(self) -> Option<egui::Event> {
        match self {
            Clip::Text(text) => Some(egui::Event::Paste(text.replace("\r\n", "\n"))),
            Clip::Image => Some(egui::Event::PasteImage(Arc::new(egui::ColorImage::filled(
                [1, 1],
                egui::Color32::TRANSPARENT,
            )))),
            Clip::Empty => None,
        }
    }
}

/// Cuánto se espera a que llegue lo copiado en otro dispositivo, y cada cuánto se mira.
const REMOTE_WAIT: Duration = Duration::from_secs(8);
const REMOTE_RETRY: Duration = Duration::from_millis(150);
/// Hasta cuándo se reintenta un ⌘V que encontró el portapapeles remoto aún vacío.
static PENDING: Mutex<Option<Instant>> = Mutex::new(None);

/// Portapapeles de prueba: con `COLIBRI_SCRIPT` y `COLIBRI_CLIPBOARD`, ⌘V lee de aquí (al
/// empezar, el texto de la variable) y lo que copia el panel de cambios se queda aquí; el del
/// sistema no se lee ni se toca. Para probar copiar y pegar sin pisar lo del usuario.
fn fake() -> Option<&'static Mutex<String>> {
    static FAKE: std::sync::OnceLock<Option<Mutex<String>>> = std::sync::OnceLock::new();
    FAKE.get_or_init(|| {
        std::env::var_os("COLIBRI_SCRIPT")?;
        let text = std::env::var("COLIBRI_CLIPBOARD").ok()?;
        Some(Mutex::new(text.replace("\\n", "\n")))
    })
    .as_ref()
}

/// Copia `text` al portapapeles (al de prueba si lo hay, ver `fake`).
pub fn copy(ctx: &egui::Context, text: String) {
    match fake() {
        Some(m) => *m.lock().unwrap_or_else(|e| e.into_inner()) = text,
        None => ctx.copy_text(text),
    }
}

fn read() -> Clip {
    if let Some(m) = fake() {
        let text = m.lock().unwrap_or_else(|e| e.into_inner()).clone();
        return if text.is_empty() {
            Clip::Empty
        } else {
            Clip::Text(text)
        };
    }
    // SAFETY: mensajes a NSPasteboard con los tipos que documenta AppKit; se llama desde el
    // hilo principal (el de la interfaz).
    unsafe {
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if pb.is_null() {
            return Clip::Empty;
        }
        let files = file_paths(pb);
        if !files.is_empty() {
            return Clip::Text(files.join(" "));
        }
        let plain = NSString::from_str("public.utf8-plain-text");
        let text: Option<Retained<NSString>> = msg_send![pb, stringForType: &*plain];
        if let Some(text) = text.map(|t| t.to_string()).filter(|t| !t.is_empty()) {
            return Clip::Text(text);
        }
        // «public.image» abarca PNG, TIFF, JPEG, HEIC…
        let image = NSString::from_str("public.image");
        let types: *mut AnyObject = msg_send![class!(NSArray), arrayWithObject: &*image];
        let has_image: bool = msg_send![pb, canReadItemWithDataConformingToTypes: types];
        if has_image { Clip::Image } else { Clip::Empty }
    }
}

/// Rutas de los archivos del portapapeles, escapadas para el shell como al arrastrarlos a
/// Terminal. Van antes que el texto: Finder acompaña el archivo con su nombre a secas.
///
/// SAFETY: `pb` debe ser un NSPasteboard válido.
unsafe fn file_paths(pb: *mut AnyObject) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let items: *mut AnyObject = msg_send![pb, pasteboardItems];
        if items.is_null() {
            return out;
        }
        let file_url = NSString::from_str("public.file-url");
        let count: usize = msg_send![items, count];
        for i in 0..count {
            let item: *mut AnyObject = msg_send![items, objectAtIndex: i];
            let text: Option<Retained<NSString>> = msg_send![item, stringForType: &*file_url];
            let Some(text) = text else { continue };
            // Pasa por NSURL para resolver las referencias de archivo (file:///.file/id=…).
            let url: *mut AnyObject = msg_send![class!(NSURL), URLWithString: &*text];
            if url.is_null() {
                continue;
            }
            let path: Option<Retained<NSString>> = msg_send![url, path];
            if let Some(path) = path.map(|p| p.to_string()).filter(|p| !p.is_empty()) {
                out.push(escape(&path));
            }
        }
    }
    out
}

/// La ruta lista para pegarla en el shell: con `\\` delante de lo que este interpretaría.
pub fn escape(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if !(c.is_alphanumeric() || "-_./@+:,%=~".contains(c)) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Lo que pegaría ⌘V ahora mismo, para «Pegar» del menú del clic derecho: archivos, texto o
/// el aviso de una imagen, en el mismo orden. Sin la espera de lo que llega por Continuity.
pub fn paste_event() -> Option<egui::Event> {
    read().event()
}

/// Cambia las pulsaciones de ⌘C, ⌘X y ⌘V por los eventos de portapapeles de egui (eframe
/// arranca con `clipboard_shortcuts: false`, así que llegan como teclas normales). Con una
/// imagen y sin texto sale `PasteImage` con una imagen vacía: solo importa el aviso.
pub fn translate(ctx: &egui::Context, events: &mut Vec<egui::Event>) {
    let mut out = Vec::with_capacity(events.len());
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    for ev in events.drain(..) {
        let egui::Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } = &ev
        else {
            out.push(ev);
            continue;
        };
        // Cualquier otra tecla cancela un pegado que seguía esperando al iPhone.
        *pending = None;
        let cmd = modifiers.command_only();
        match key {
            Key::Copy => out.push(egui::Event::Copy),
            Key::C if cmd => out.push(egui::Event::Copy),
            Key::Cut => out.push(egui::Event::Cut),
            Key::X if cmd => out.push(egui::Event::Cut),
            Key::Paste | Key::V if *key == Key::Paste || cmd => match read() {
                Clip::Empty => {
                    let remote = is_remote();
                    log(remote);
                    if remote {
                        *pending = Some(Instant::now() + REMOTE_WAIT);
                    }
                }
                clip => out.extend(clip.event()),
            },
            _ => out.push(ev),
        }
    }
    // Lo copiado en el iPhone se anuncia antes de haber llegado: el primer ⌘V puede no
    // encontrar nada todavía. Se reintenta un rato en vez de perder la pulsación.
    if let Some(deadline) = *pending {
        match read() {
            Clip::Empty if Instant::now() < deadline => ctx.request_repaint_after(REMOTE_RETRY),
            clip => {
                out.extend(clip.event());
                *pending = None;
            }
        }
    }
    *events = out;
}

/// True si lo que hay en el portapapeles viene de otro dispositivo (Continuity).
fn is_remote() -> bool {
    // SAFETY: como en `read`.
    unsafe {
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        if pb.is_null() {
            return false;
        }
        let types: *mut AnyObject = msg_send![pb, types];
        if types.is_null() {
            return false;
        }
        let remote = NSString::from_str("com.apple.is-remote-clipboard");
        msg_send![types, containsObject: &*remote]
    }
}

/// Deja constancia de un ⌘V que no encontró nada (solo los *tipos* anunciados, nunca el
/// contenido) en `~/Library/Logs/Colibri/pegado.log`, para poder diagnosticarlo después.
fn log(remote: bool) {
    use std::io::Write;
    let Some(dir) = dirs::home_dir().map(|h| h.join("Library/Logs/Colibri")) else {
        return;
    };
    let mut types = Vec::new();
    // SAFETY: como en `read`.
    unsafe {
        let pb: *mut AnyObject = msg_send![class!(NSPasteboard), generalPasteboard];
        let list: *mut AnyObject = if pb.is_null() {
            std::ptr::null_mut()
        } else {
            msg_send![pb, types]
        };
        if !list.is_null() {
            let count: usize = msg_send![list, count];
            for i in 0..count {
                let t: Option<Retained<NSString>> = msg_send![list, objectAtIndex: i];
                types.extend(t.map(|t| t.to_string()));
            }
        }
    }
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("pegado.log"))
    {
        let _ = writeln!(
            f,
            "{secs} ⌘V sin contenido; remoto={remote}; tipos={types:?}"
        );
    }
}
