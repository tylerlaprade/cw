const MAX_LENGTH: usize = 50;

pub fn slugify(name: &str) -> String {
    let mut slug = String::with_capacity(name.len());
    for character in name.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.truncate(MAX_LENGTH);
    slug.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::slugify;

    #[test]
    fn session_names_become_folder_safe() {
        assert_eq!(slugify("Lobby design"), "lobby-design");
        assert_eq!(slugify("Queen › Conway trailer"), "queen-conway-trailer");
        assert_eq!(slugify("  --QG upgrades!! "), "qg-upgrades");
        assert_eq!(slugify("›"), "");
    }

    #[test]
    fn long_names_are_cut_without_a_trailing_dash() {
        let slug = slugify("one two three four five six seven eight nine ten eleven twelve");
        assert!(slug.len() <= 50);
        assert!(!slug.ends_with('-'));
    }
}
