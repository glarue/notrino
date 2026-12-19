//! Built-in palettes and the five color roles.

use super::color::Rgba;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Bg,
    Text,
    Accent,
    Highlight,
    Tag,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roles {
    pub bg: Rgba,
    pub text: Rgba,
    pub accent: Rgba,
    pub highlight: Rgba,
    pub tag: Rgba,
}

impl Roles {
    pub fn get(&self, role: Role) -> Rgba {
        match role {
            Role::Bg => self.bg,
            Role::Text => self.text,
            Role::Accent => self.accent,
            Role::Highlight => self.highlight,
            Role::Tag => self.tag,
        }
    }

    pub fn set(&mut self, role: Role, c: Rgba) {
        match role {
            Role::Bg => self.bg = c,
            Role::Text => self.text = c,
            Role::Accent => self.accent = c,
            Role::Highlight => self.highlight = c,
            Role::Tag => self.tag = c,
        }
    }
}

pub struct Palette {
    pub id: &'static str,
    pub name: &'static str,
    pub dark: Roles,
    pub light: Roles,
}

pub const DEFAULT_ID: &str = "graphite";

fn h(s: &str) -> Rgba {
    Rgba::hex(s).expect("built-in palette hex")
}

fn roles(bg: &str, text: &str, accent: &str, tag: &str) -> Roles {
    Roles { bg: h(bg), text: h(text), accent: h(accent), highlight: h("#fcbf49"), tag: h(tag) }
}

pub fn builtins() -> &'static [Palette] {
    static P: std::sync::OnceLock<[Palette; 3]> = std::sync::OnceLock::new();
    P.get_or_init(|| {
        [
            Palette {
                id: "graphite",
                name: "Graphite",
                dark: roles("#1a1b1b", "#eaebed", "#adb9c5", "#cdc7dc"),
                light: roles("#f2f3f5", "#212223", "#38444f", "#665f75"),
            },
            Palette {
                id: "clay",
                name: "Clay",
                dark: roles("#221d18", "#e5e1d9", "#ad9a8c", "#caaca7"),
                light: roles("#faf3ea", "#26211c", "#735f4f", "#795b56"),
            },
            Palette {
                id: "slate",
                name: "Slate",
                dark: roles("#171b1e", "#dadfe1", "#8a9cd4", "#d793b3"),
                light: roles("#eff6fa", "#1f2224", "#5668a3", "#964d72"),
            },
        ]
    })
}

pub fn by_id(id: &str) -> Option<&'static Palette> {
    builtins().iter().find(|p| p.id == id)
}

/// Light-mode value for a dark-mode role (for overrides with no light value).
pub fn derive_light(role: Role, dark: Rgba) -> Rgba {
    let (_, c, h) = dark.to_oklch();
    let a = dark.a;
    match role {
        Role::Bg => Rgba::from_oklch(0.97, (c * 1.2).min(0.01), h, a),
        Role::Text => Rgba::from_oklch(0.25, c.max(0.004), h, a),
        Role::Accent => Rgba::from_oklch(0.55, (c * 1.1).min(0.08), h, a),
        Role::Tag => Rgba::from_oklch(0.52, (c * 1.2).min(0.10), h, a),
        Role::Highlight => dark,
    }
}
