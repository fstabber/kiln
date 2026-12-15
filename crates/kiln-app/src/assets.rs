//! Icons compiled into the binary, so nothing is loaded from disk or the network.
//!
//! Interface icons come from the Lucide font: draw one with [`icon`]. Brand
//! marks are local files.
use gpui::{div, img, prelude::*, px, App, AssetSource, Div, FontWeight, Result, SharedString};
pub use lucide_icons::Icon;
use std::borrow::Cow;

/// Family name inside the Lucide font file.
pub(crate) const ICON_FONT: &str = "lucide";

/// Make [`icon`] drawable. Call once at startup.
pub fn load_icon_font(cx: &App) -> Result<()> {
    cx.text_system().add_fonts(vec![Cow::Borrowed(lucide_icons::LUCIDE_FONT_BYTES)])
}

/// A Lucide icon filling a `size` pixel square, in the surrounding text color.
pub fn icon(icon: Icon, size: f32) -> Div {
    div().flex().flex_shrink_0().items_center().justify_center().size(px(size))
        .font_family(ICON_FONT).font_weight(FontWeight::NORMAL)
        .text_size(px(size)).line_height(px(size))
        .child(char::from(icon).to_string())
}

pub const CLAUDE: &str = "icons/claude.svg";
pub const OPENAI: &str = "icons/openai.svg";
pub const OPENCODE: &str = "icons/opencode.svg";

pub const GEMINI: &str = "icons/google.svg";

/// Draw the Gemini mark with its original colors.
pub fn gemini_icon(size: f32) -> impl IntoElement {
    img(GEMINI).flex_shrink_0().size(px(size))
}

/// Model makers' marks, with the maker keys model IDs use.
const MAKER_LOGOS: &[(&[&str], &str, &[u8])] = &[
    (&["google"], GEMINI, include_bytes!("../assets/icons/google.svg")),
    (&["deepseek"], "icons/deepseek.svg", include_bytes!("../assets/icons/deepseek.svg")),
    (&["xai", "x-ai"], "icons/xai.svg", include_bytes!("../assets/icons/xai.svg")),
    (&["qwen"], "icons/qwen.svg", include_bytes!("../assets/icons/qwen.svg")),
    (&["moonshotai"], "icons/moonshot.svg", include_bytes!("../assets/icons/moonshot.svg")),
    (&["z-ai", "zai", "zhipuai"], "icons/zai.svg", include_bytes!("../assets/icons/zai.svg")),
    (&["meta", "meta-llama"], "icons/meta.svg", include_bytes!("../assets/icons/meta.svg")),
    (&["mistral", "mistralai"], "icons/mistral.svg", include_bytes!("../assets/icons/mistral.svg")),
    (&["minimax"], "icons/minimax.svg", include_bytes!("../assets/icons/minimax.svg")),
    (&["nvidia"], "icons/nvidia.svg", include_bytes!("../assets/icons/nvidia.svg")),
    (&["cohere"], "icons/cohere.svg", include_bytes!("../assets/icons/cohere.svg")),
    (&["perplexity"], "icons/perplexity.svg", include_bytes!("../assets/icons/perplexity.svg")),
    (&["openrouter"], "icons/openrouter.svg", include_bytes!("../assets/icons/openrouter.svg")),
    (&["microsoft"], "icons/microsoft.svg", include_bytes!("../assets/icons/microsoft.svg")),
    (&["amazon", "amazon-bedrock"], "icons/amazon.svg", include_bytes!("../assets/icons/amazon.svg")),
];

/// The mark of a model maker, like `deepseek` in `openrouter/deepseek/…`.
pub fn maker_logo(maker: &str) -> Option<&'static str> {
    MAKER_LOGOS.iter().find(|(keys, _, _)| keys.contains(&maker)).map(|(_, path, _)| *path)
}

// GPUI rasterizes an SVG image at twice the size the file declares and shrinks it
// with plain bilinear filtering, so each brand file declares the size it is drawn
// at. A larger one comes out jagged.

/// Size of the mark files, in pixels.
pub const LOGO_SIZE: f32 = 56.;
/// Width and height of the lockup files, in pixels.
pub const LOCKUP_SIZE: (f32, f32) = (45., 18.);

/// The Kiln mark, drawn for dark and for light backgrounds.
pub const LOGO_DARK: &str = "brand/kiln-mark-dark.svg";
pub const LOGO_LIGHT: &str = "brand/kiln-mark-light.svg";
/// The small mark beside the "kiln" wordmark. The text is outlines, so it looks
/// the same with any installed fonts.
pub const LOCKUP_DARK: &str = "brand/kiln-lockup-dark.svg";
pub const LOCKUP_LIGHT: &str = "brand/kiln-lockup-light.svg";

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            CLAUDE => Some(Cow::Borrowed(include_bytes!("../assets/icons/claude.svg"))),
            OPENAI => Some(Cow::Borrowed(include_bytes!("../assets/icons/openai.svg"))),
            OPENCODE => Some(Cow::Borrowed(include_bytes!("../assets/icons/opencode.svg"))),
            LOGO_DARK => Some(Cow::Borrowed(include_bytes!("../assets/brand/kiln-mark-dark.svg"))),
            LOGO_LIGHT => Some(Cow::Borrowed(include_bytes!("../assets/brand/kiln-mark-light.svg"))),
            LOCKUP_DARK => Some(Cow::Borrowed(include_bytes!("../assets/brand/kiln-lockup-dark.svg"))),
            LOCKUP_LIGHT => Some(Cow::Borrowed(include_bytes!("../assets/brand/kiln-lockup-light.svg"))),
            _ => MAKER_LOGOS.iter().find(|(_, logo, _)| *logo == path).map(|(_, _, bytes)| Cow::Borrowed(*bytes)),
        })
    }

    fn list(&self, _path: &str) -> Result<Vec<SharedString>> {
        let fixed = [CLAUDE, OPENAI, OPENCODE, LOGO_DARK, LOGO_LIGHT, LOCKUP_DARK, LOCKUP_LIGHT];
        Ok(fixed.into_iter().chain(MAKER_LOGOS.iter().map(|(_, path, _)| *path)).map(SharedString::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_files_declare_the_size_they_are_drawn_at() {
        let mark = (LOGO_SIZE, LOGO_SIZE);
        for (path, (width, height)) in [
            (LOGO_DARK, mark),
            (LOGO_LIGHT, mark),
            (LOCKUP_DARK, LOCKUP_SIZE),
            (LOCKUP_LIGHT, LOCKUP_SIZE),
        ] {
            let file = Assets.load(path).unwrap().unwrap();
            let size = format!("width=\"{width}\" height=\"{height}\">");
            assert!(String::from_utf8_lossy(&file).contains(&size), "{path}");
        }
    }
}
