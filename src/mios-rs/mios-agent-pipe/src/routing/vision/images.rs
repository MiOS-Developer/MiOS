// AI-hint: Fetches the remote pictures of a chat request and puts them in as inline PNGs, one frame of an animation.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs, src/mios-rs/mios-agent-pipe/src/routing/vision_context.rs
use super::is_image;
use crate::{
    app::App, http, kernel::config::cfg_num, py,
    routing::vision_context::resolve_media_url_from_html,
};
use base64::Engine;
use serde_json::{json, Value};
use std::{io::Cursor, sync::Arc};

/// The picture as an inline PNG, from an image address or from the page that shows it.
async fn fetch_image(app: &Arc<App>, url: &str) -> Result<String, String> {
    let limit = cfg_num(app, &Value::Null, "MIOS_VISION_MAX_BYTES", "", 40i64 << 20);
    let limit = usize::try_from(limit).unwrap_or(0);
    let fetch = |url: &str| {
        http::get(url)
            .header("user-agent", "Mozilla/5.0 (MiOS vision fetch)")
            .redirects(true)
            .timeout(http::Timeout {
                connect: Some(10.0),
                read: Some(20.0),
            })
            .send()
    };
    let mut reply = fetch(url).await.map_err(|e| e.to_string())?;
    let kind = reply
        .header("content-type")
        .unwrap_or_default()
        .to_lowercase();
    if !kind.starts_with("image/") {
        let page = reply.text().await.map_err(|e| e.to_string())?;
        let media = resolve_media_url_from_html(&page).ok_or("the page names no picture")?;
        reply = fetch(&media).await.map_err(|e| e.to_string())?;
    }
    let data = reply
        .bytes_limited(limit)
        .await
        .map_err(|e| e.to_string())?;
    let png = tokio::task::spawn_blocking(move || as_png(&data))
        .await
        .map_err(|e| e.to_string())??;
    let text = base64::engine::general_purpose::STANDARD.encode(png);
    Ok(format!("data:image/png;base64,{text}"))
}

/// An RGB PNG of the picture; of an animation, its middle frame.
fn as_png(data: &[u8]) -> Result<Vec<u8>, String> {
    use image::{codecs, AnimationDecoder, DynamicImage, ImageFormat, ImageReader};
    // The size at which the Python library refused a picture as a decompression bomb.
    const MAX_PIXELS: u64 = 178_956_970;
    let why = |e: image::ImageError| e.to_string();
    let reader = || ImageReader::new(Cursor::new(data)).with_guessed_format();
    let sized = reader().map_err(|e| e.to_string())?;
    let format = sized.format();
    let (width, height) = sized.into_dimensions().map_err(why)?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("the picture is too large".into());
    }
    let frames = || -> Result<Option<image::Frames>, image::ImageError> {
        let data = Cursor::new(data);
        Ok(match format {
            Some(ImageFormat::Gif) => Some(codecs::gif::GifDecoder::new(data)?.into_frames()),
            Some(ImageFormat::Png) => {
                let png = codecs::png::PngDecoder::new(data)?;
                png.is_apng()?
                    .then(|| png.apng())
                    .transpose()?
                    .map(AnimationDecoder::into_frames)
            }
            Some(ImageFormat::WebP) => {
                let webp = codecs::webp::WebPDecoder::new(data)?;
                webp.has_animation().then(|| webp.into_frames())
            }
            _ => None,
        })
    };
    // Counted first, so that only one frame is ever held.
    let count = frames()
        .map_err(why)?
        .map_or(0, |all| all.take_while(Result::is_ok).count());
    let picture = if count > 1 {
        let middle = frames()
            .map_err(why)?
            .and_then(|mut all| all.nth(count / 2));
        let frame = middle.ok_or("the animation has no frame")?.map_err(why)?;
        DynamicImage::ImageRgba8(frame.into_buffer())
    } else {
        let whole = reader().map_err(|e| e.to_string())?;
        whole.decode().map_err(why)?
    };
    let mut png = Cursor::new(Vec::new());
    picture
        .to_rgb8()
        .write_to(&mut png, ImageFormat::Png)
        .map_err(why)?;
    Ok(png.into_inner())
}

/// Replace every remote picture with an inline one; false when any could not be had.
pub(super) async fn inline_all(app: &Arc<App>, messages: &mut Value) -> bool {
    let mut complete = true;
    for message in messages.as_array_mut().into_iter().flatten() {
        let parts = message.get_mut("content").and_then(Value::as_array_mut);
        for part in parts.into_iter().flatten() {
            if is_image(part) {
                complete &= inline(app, part).await;
            }
        }
    }
    complete
}

/// False when the part's remote picture could not be had. An inline picture stays as it is.
async fn inline(app: &Arc<App>, part: &mut Value) -> bool {
    let held = &part["image_url"];
    let url = held
        .as_str()
        .or_else(|| held["url"].as_str())
        .unwrap_or_default()
        .to_owned();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return true;
    }
    let shown = py::head(&url, 80);
    match fetch_image(app, &url).await {
        Ok(inline) => {
            crate::info!(
                "vision: inlined remote image ({}B png) from {shown}",
                inline.len()
            );
            if part["image_url"].is_object() {
                part["image_url"]["url"] = inline.into();
            } else {
                part["image_url"] = json!({"url": inline});
            }
            true
        }
        Err(why) => {
            crate::warning!("vision image inline failed for {shown}: {why}");
            false
        }
    }
}
