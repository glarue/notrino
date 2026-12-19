//! Tag colors: [`notrino_app::theme::tags`], and a tag as a Slint row shows it, which stays here.
pub use notrino_app::theme::tags::*;

/// A tag as a Slint row shows it: its text as given, and its hue index for `Theme.tag-text`.
pub fn tag_ref(text: &str) -> crate::TagRef {
    crate::TagRef { text: text.into(), hue: tag_hue(text) as i32, hit: false }
}

/// The tags of a row as a Slint model.
pub fn tag_model<S: AsRef<str>>(tags: &[S]) -> slint::ModelRc<crate::TagRef> {
    slint::ModelRc::new(slint::VecModel::from(tags.iter().map(|t| tag_ref(t.as_ref())).collect::<Vec<_>>()))
}

/// A search row's pills (`panel::search::hit_pills`) as a Slint model: each tag, and whether it matched.
pub fn tag_model_hits(pills: &[(String, bool)]) -> slint::ModelRc<crate::TagRef> {
    slint::ModelRc::new(slint::VecModel::from(pills.iter().map(|(t, hit)| crate::TagRef { hit: *hit, ..tag_ref(t) }).collect::<Vec<_>>()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tag_model_hits_carries_each_pills_hit() {
        use slint::Model;
        let m = tag_model_hits(&[("work".to_string(), true), ("Idea/x".to_string(), false)]);
        let got: Vec<(String, i32, bool)> = m.iter().map(|t| (t.text.to_string(), t.hue, t.hit)).collect();
        assert_eq!(got, [("work".to_string(), tag_hue("work") as i32, true), ("Idea/x".to_string(), tag_hue("idea") as i32, false)]);
    }
}
