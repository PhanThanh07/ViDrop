use gpui::{Hsla, rgb, rgba};

#[derive(Clone, Copy)]
pub struct ThemePalette {
    pub bg_app: Hsla,
    pub bg_card: Hsla,
    pub bg_card_sub: Hsla,
    pub border: Hsla,
    pub border_active: Hsla,
    pub text_main: Hsla,
    pub text_muted: Hsla,
    pub text_dim: Hsla,
    pub primary: Hsla,
    pub primary_hover: Hsla,
    pub primary_glow: Hsla,
    pub primary_soft_bg: Hsla,
    pub primary_soft_border: Hsla,
    pub success: Hsla,
    pub badge_live_bg: Hsla,
    pub badge_live_text: Hsla,
    pub badge_live_border: Hsla,
    pub danger: Hsla,
    pub danger_hover: Hsla,
    pub danger_soft_bg: Hsla,
    pub danger_soft_border: Hsla,
    pub btn_outline_bg: Hsla,
    pub btn_outline_hover: Hsla,
    pub file_hover_bg: Hsla,
    pub toast_bg: Hsla,
    pub toast_text: Hsla,
    pub modal_backdrop: Hsla,
    pub banner_bg: Hsla,
    pub ghost_hover: Hsla,
}

impl ThemePalette {
    pub fn light() -> Self {
        Self {
            bg_app: rgb(0xf1f5f9).into(),
            bg_card: rgb(0xffffff).into(),
            bg_card_sub: rgb(0xf8fafc).into(),
            border: rgb(0xe2e8f0).into(),
            border_active: rgba(0x0284c766).into(),
            text_main: rgb(0x0f172a).into(),
            text_muted: rgb(0x64748b).into(),
            text_dim: rgb(0x94a3b8).into(),
            primary: rgb(0x0284c7).into(),
            primary_hover: rgb(0x0369a1).into(),
            primary_glow: rgba(0x0284c726).into(),
            primary_soft_bg: rgba(0x0284c714).into(),
            primary_soft_border: rgba(0x0284c74d).into(),
            success: rgb(0x10b981).into(),
            badge_live_bg: rgba(0x10b9811f).into(),
            badge_live_text: rgb(0x059669).into(),
            badge_live_border: rgba(0x10b9814d).into(),
            danger: rgb(0xef4444).into(),
            danger_hover: rgb(0xdc2626).into(),
            danger_soft_bg: rgba(0xef444424).into(),
            danger_soft_border: rgba(0xef444459).into(),
            btn_outline_bg: rgb(0xf8fafc).into(),
            btn_outline_hover: rgb(0xe2e8f0).into(),
            file_hover_bg: rgb(0xf1f5f9).into(),
            toast_bg: rgb(0x0f172a).into(),
            toast_text: rgb(0xf8fafc).into(),
            modal_backdrop: rgba(0x0f172aa6).into(),
            banner_bg: rgba(0x0284c71a).into(),
            ghost_hover: rgba(0x0000000d).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            bg_app: rgb(0x090d16).into(),
            bg_card: rgb(0x111827).into(),
            bg_card_sub: rgb(0x162032).into(),
            border: rgba(0xffffff14).into(),
            border_active: rgba(0x38bdf866).into(),
            text_main: rgb(0xf8fafc).into(),
            text_muted: rgb(0x94a3b8).into(),
            text_dim: rgb(0x64748b).into(),
            primary: rgb(0x0284c7).into(),
            primary_hover: rgb(0x0369a1).into(),
            primary_glow: rgba(0x0284c740).into(),
            primary_soft_bg: rgba(0x0284c726).into(),
            primary_soft_border: rgba(0x38bdf859).into(),
            success: rgb(0x10b981).into(),
            badge_live_bg: rgba(0x10b98126).into(),
            badge_live_text: rgb(0x34d399).into(),
            badge_live_border: rgba(0x10b98166).into(),
            danger: rgb(0xef4444).into(),
            danger_hover: rgb(0xdc2626).into(),
            danger_soft_bg: rgba(0xef444426).into(),
            danger_soft_border: rgba(0xef444466).into(),
            btn_outline_bg: rgba(0xffffff0a).into(),
            btn_outline_hover: rgba(0xffffff14).into(),
            file_hover_bg: rgba(0xffffff0d).into(),
            toast_bg: rgb(0x1e293b).into(),
            toast_text: rgb(0xf8fafc).into(),
            modal_backdrop: rgba(0x000000b8).into(),
            banner_bg: rgba(0x38bdf81f).into(),
            ghost_hover: rgba(0xffffff1a).into(),
        }
    }

    pub fn for_mode(dark_mode: bool) -> Self {
        if dark_mode {
            Self::dark()
        } else {
            Self::light()
        }
    }
}
