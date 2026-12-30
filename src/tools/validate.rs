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
        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
        "{name} doit être un ID numérique (reçu : {value:?})"
    );
    Ok(value)
}

/// Drops a leading `@`. The rest ends up in a URL, hence the strict character set.
pub fn username(value: &str) -> Result<&str> {
    let name = value.trim();
    let name = name.strip_prefix('@').unwrap_or(name);
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "nom d'utilisateur invalide : {value:?}"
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
    values
        .iter()
        .map(|value| username(value).map(str::to_owned))
        .collect()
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

pub fn media(path: &str) -> Result<&Path> {
    let path = Path::new(path);
    ensure!(
        path.is_absolute(),
        "media_path doit être un chemin absolu : {}",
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
    fn bulk_size_is_bounded() {
        let users = |n| vec!["user".to_string(); n];
        assert!(usernames(&users(0)).is_err());
        assert_eq!(usernames(&users(20)).unwrap().len(), 20);
        assert!(usernames(&users(21)).is_err());
    }
}
