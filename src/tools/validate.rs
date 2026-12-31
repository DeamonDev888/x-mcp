//! Argument checks made before a page is opened.
use crate::scraper::split_content;
use anyhow::{Result, ensure};
use std::path::Path;

pub const MAX_TWEET_CHARS: usize = 280;
pub const MAX_BULK_USERS: usize = 20;

/// The TypeScript schema says "number", so fractions and out-of-range values are accepted.
pub fn limit(limit: f64) -> usize {
    limit.clamp(1.0, 100.0) as usize
}

pub fn text<'a>(name: &str, value: &'a str) -> Result<&'a str> {
    ensure!(!value.trim().is_empty(), "{name} est vide");
    Ok(value)
}

pub fn id<'a>(name: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    ensure!(
        (1..=20).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit()),
        "{name} doit être un ID numérique (reçu : {value:?})"
    );
    Ok(value)
}

/// Drops a leading `@`. The rest ends up in a URL, hence the strict character set.
pub fn username(value: &str) -> Result<&str> {
    let name = value.trim();
    let name = name.strip_prefix('@').unwrap_or(name);
    ensure!(
        (1..=15).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "nom d'utilisateur invalide : {value:?} (1 à 15 lettres, chiffres ou _, sans URL)"
    );
    Ok(name)
}

pub fn usernames(values: &[String]) -> Result<Vec<String>> {
    ensure!(!values.is_empty(), "usernames est vide");
    ensure!(
        values.len() <= MAX_BULK_USERS,
        "{} utilisateurs demandés, maximum {MAX_BULK_USERS} par appel",
        values.len()
    );
    let mut names: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        let name = username(value)?;
        // X ignores case: the same account is not worth a second page.
        if !names.iter().any(|known| known.eq_ignore_ascii_case(name)) {
            names.push(name.to_owned());
        }
    }
    Ok(names)
}

/// Measured as X does, so that an accepted text is never split into a thread.
pub fn tweet(content: &str) -> Result<&str> {
    let length = text("content", content)?.chars().count();
    ensure!(
        split_content(content).len() == 1,
        "tweet trop long : {length} caractères, maximum {MAX_TWEET_CHARS} (un lien compte 23, un \
         caractère CJK ou un emoji 2)"
    );
    Ok(content)
}

/// The limits of X's own forms, checked here so that nothing is opened for a refused value.
fn at_most(what: &str, value: Option<&str>, max: usize) -> Result<()> {
    let length = value.map_or(0, |v| v.chars().count());
    ensure!(
        length <= max,
        "{what} : {length} caractères, maximum {max} caractères"
    );
    Ok(())
}

pub fn list_fields(name: Option<&str>, description: Option<&str>) -> Result<()> {
    if let Some(name) = name {
        at_most("name", Some(text("name", name)?.trim()), 25)?;
    }
    at_most("description", description, 100)
}

pub fn profile_fields(
    name: Option<&str>,
    bio: Option<&str>,
    location: Option<&str>,
    website: Option<&str>,
    avatar: Option<&str>,
    banner: Option<&str>,
) -> Result<()> {
    for (what, path) in [("avatar_path", avatar), ("banner_path", banner)] {
        if let Some(path) = path {
            file(what, path)?;
        }
    }
    changes(&[
        avatar.is_some(),
        banner.is_some(),
        name.is_some(),
        bio.is_some(),
        location.is_some(),
        website.is_some(),
    ])?;
    if let Some(name) = name {
        text("name", name)?;
    }
    at_most("name", name, 50)?;
    at_most("bio", bio, 160)?;
    at_most("location", location, 30)?;
    at_most("website", website, 100)
}

/// Refuses an update that names nothing to change.
pub fn changes(given: &[bool]) -> Result<()> {
    ensure!(
        given.contains(&true),
        "aucun champ à modifier : donnez-en au moins un"
    );
    Ok(())
}

pub fn media(path: &str) -> Result<&Path> {
    file("media_path", path)
}

fn file<'a>(what: &str, path: &'a str) -> Result<&'a Path> {
    let path = Path::new(path);
    ensure!(
        path.is_absolute(),
        "{what} doit être un chemin absolu : {}",
        path.display()
    );
    ensure!(
        path.is_file(),
        "fichier média introuvable : {}",
        path.display()
    );
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_is_clamped() {
        assert_eq!([-3.0, 0.0, 1.0, 10.9, 500.0].map(limit), [1, 1, 1, 10, 100]);
    }

    #[test]
    fn tweet_length_counts_characters_not_bytes() {
        assert!(tweet(&"é".repeat(280)).is_ok());
        assert!(tweet(&"e".repeat(281)).is_err());
        assert!(tweet(" \n").is_err());
        assert!(tweet(&"漢".repeat(140)).is_ok());
        assert!(tweet(&"漢".repeat(141)).is_err());
    }

    #[test]
    fn identifiers_cannot_alter_a_url() {
        assert_eq!(username(" @DeItaone ").unwrap(), "DeItaone");
        assert_eq!(id("list_id", " 123 ").unwrap(), "123");
        for bad in ["", "@", "a/b", "a?b", "é"] {
            assert!(username(bad).is_err(), "{bad}");
            assert!(id("tweet_id", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn form_limits_are_those_of_x() {
        assert!(username(&"a".repeat(16)).is_err());
        assert!(id("tweet_id", &"1".repeat(21)).is_err());
        assert!(list_fields(Some(&"é".repeat(25)), Some(&"é".repeat(100))).is_ok());
        assert!(list_fields(Some(" "), None).is_err());
        assert!(list_fields(None, Some(&"a".repeat(101))).is_err());
        // An empty string clears a field, except the name.
        assert!(profile_fields(None, Some(""), None, None, None, None).is_ok());
        assert!(profile_fields(Some(""), None, None, None, None, None).is_err());
        assert!(profile_fields(None, None, None, None, None, None).is_err());
    }

    #[test]
    fn bulk_size_is_bounded() {
        let users = |n| (0..n).map(|i| format!("user{i}")).collect::<Vec<_>>();
        let twice = ["a", "@A", "b"].map(String::from);
        assert_eq!(usernames(&twice).unwrap(), ["a", "b"]);
        assert!(usernames(&users(0)).is_err());
        assert_eq!(usernames(&users(20)).unwrap().len(), 20);
        assert!(usernames(&users(21)).is_err());
    }
}
