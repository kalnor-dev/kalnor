//! Ein Einzelbild aus dem PipeWire-Strom des freigegebenen Fensters.

use std::cell::{Cell, RefCell};
use std::os::fd::OwnedFd;
use std::rc::Rc;
use std::time::Duration;

use pipewire as pw;
use pw::spa;

use crate::bild::{Pixel, zu_rgba};
use crate::fehler::{Ergebnis, fehler};
use crate::sitzung::Frame;

fn pixel_aus(f: spa::param::video::VideoFormat) -> Option<Pixel> {
    use spa::param::video::VideoFormat as V;
    Some(match f {
        V::BGRx => Pixel::Bgrx,
        V::BGRA => Pixel::Bgra,
        V::RGBx => Pixel::Rgbx,
        V::RGBA => Pixel::Rgba,
        V::RGB => Pixel::Rgb,
        V::BGR => Pixel::Bgr,
        _ => return None,
    })
}

struct Daten {
    format: spa::param::video::VideoInfoRaw,
}

fn baue_format_pod() -> Ergebnis<Vec<u8>> {
    let obj = spa::pod::object!(
        spa::utils::SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRx,
            spa::param::video::VideoFormat::BGRA,
            spa::param::video::VideoFormat::RGBx,
            spa::param::video::VideoFormat::RGBA,
            spa::param::video::VideoFormat::RGB,
            spa::param::video::VideoFormat::BGR,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            spa::utils::Rectangle {
                width: 640,
                height: 480
            },
            spa::utils::Rectangle {
                width: 1,
                height: 1
            },
            spa::utils::Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            spa::utils::Fraction { num: 25, denom: 1 },
            spa::utils::Fraction { num: 0, denom: 1 },
            spa::utils::Fraction {
                num: 1000,
                denom: 1
            }
        ),
    );
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| fehler(format!("Pod: {e:?}")))?
    .0
    .into_inner())
}

/// Blockierend (eigener Thread, `spawn_blocking`). Genau ein Frame oder Fehler
/// nach `frist`.
///
/// # Errors
///
/// Liefert `Fehler` bei PipeWire-/Pod-/Timer-Fehlern, nicht unterstuetztem
/// Pixelformat, ungueltiger Frame-Groesse oder Ablauf von `frist`.
pub fn einzelbild(fd: OwnedFd, node: u32, frist: Duration) -> Ergebnis<Frame> {
    pw::init();
    let pw_fehler = |e: pw::Error| fehler(format!("PipeWire: {e}"));
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(pw_fehler)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(pw_fehler)?;
    let core = context.connect_fd_rc(fd, None).map_err(pw_fehler)?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "kalnor-desktop",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(pw_fehler)?;

    let ergebnis: Rc<RefCell<Option<Ergebnis<Frame>>>> = Rc::new(RefCell::new(None));
    let fertig = Rc::new(Cell::new(false));
    let (ml_proc, erg_proc, fertig_proc) = (mainloop.clone(), ergebnis.clone(), fertig.clone());

    let _listener = stream
        .add_local_listener_with_user_data(Daten {
            format: Default::default(),
        })
        .param_changed(|_, d, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let Ok((mt, st)) = spa::param::format_utils::parse_format(param) else {
                return;
            };
            if mt == spa::param::format::MediaType::Video
                && st == spa::param::format::MediaSubtype::Raw
            {
                let _ = d.format.parse(param);
            }
        })
        .process(move |stream, d| {
            if fertig_proc.get() {
                return;
            }
            let Some(mut puffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = puffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let chunk_stride = usize::try_from(data.chunk().stride()).unwrap_or(0);
            let chunk_size = data.chunk().size() as usize;
            let Some(bytes) = data.data() else { return };
            let groesse = d.format.size();
            let (b, h) = (groesse.width as usize, groesse.height as usize);
            let Some(px) = pixel_aus(d.format.format()) else {
                *erg_proc.borrow_mut() = Some(Err(fehler("Pixelformat nicht unterstuetzt")));
                fertig_proc.set(true);
                ml_proc.quit();
                return;
            };
            if b == 0 || h == 0 || chunk_size == 0 {
                return; // noch kein gueltiger Frame
            }
            let stride = if chunk_stride > 0 {
                chunk_stride
            } else {
                b * px.bytes()
            };
            let nutz = &bytes[..chunk_size.min(bytes.len())];
            *erg_proc.borrow_mut() = Some(zu_rgba(px, b, h, stride, nutz).map(|rgba| Frame {
                rgba,
                breite: b,
                hoehe: h,
            }));
            fertig_proc.set(true);
            ml_proc.quit();
        })
        .register()
        .map_err(pw_fehler)?;

    let bytes = baue_format_pod()?;
    let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or_else(|| fehler("Pod ungueltig"))?];

    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(pw_fehler)?;

    // Frist: Timer beendet die Schleife.
    let ml_zeit = mainloop.clone();
    let zeit = mainloop.loop_().add_timer(move |_| ml_zeit.quit());
    zeit.update_timer(Some(frist), None)
        .into_result()
        .map_err(|e| fehler(format!("Timer: {e}")))?;
    mainloop.run();
    let _ = stream.disconnect();
    let r = ergebnis.borrow_mut().take();
    r.unwrap_or_else(|| Err(fehler("kein Bild innerhalb der Frist")))
}
