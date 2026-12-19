//! Global shortcuts: [`notrino_app::hotkey`], and the two functions over winit's key types, which stay here.
pub use notrino_app::hotkey::*;

/// The recordable key a winit key code names (winit's variants carry the `Code` names), else `None`.
pub fn token(k: slint::winit_030::winit::keyboard::KeyCode) -> Option<&'static str> {
    token_named(&format!("{k:?}"))
}

/// winit's modifiers as a chord's: Super is ⌘ on macOS and the Windows key elsewhere, as `Mods::cmd` is.
pub fn mods_of(m: slint::winit_030::winit::keyboard::ModifiersState) -> Mods {
    Mods { ctrl: m.control_key(), alt: m.alt_key(), shift: m.shift_key(), cmd: m.super_key() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_recordable_key_is_one_global_hotkey_accepts() {
        use slint::winit_030::winit::keyboard::KeyCode;
        for t in TOKENS {
            let c = Chord::parse(&format!("Alt+{t}")).unwrap_or_else(|| panic!("{t}"));
            assert_eq!(c.key, t);
            assert_eq!(Chord::parse(&c.canonical()), Some(c.clone()));
        }
        assert_eq!((token(KeyCode::KeyK), token(KeyCode::Digit0), token(KeyCode::BracketLeft)), (Some("KeyK"), Some("Digit0"), Some("BracketLeft")));
        assert_eq!((token(KeyCode::ShiftLeft), token(KeyCode::SuperLeft), token(KeyCode::Fn)), (None, None, None));
    }

    #[test]
    fn winit_modifiers_map_to_mods() {
        use slint::winit_030::winit::keyboard::ModifiersState as M;
        assert_eq!(mods_of(M::SUPER | M::SHIFT), Mods { cmd: true, shift: true, ..Default::default() });
        assert_eq!(mods_of(M::CONTROL | M::ALT), Mods { ctrl: true, alt: true, ..Default::default() });
    }
}
