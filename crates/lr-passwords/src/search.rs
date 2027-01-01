//! Finding items by what is not secret about them.

use crate::ItemSummary;

/// The items that match every word of `query`, best first. An empty query
/// matches all of them.
pub fn search(items: &[ItemSummary], query: &str) -> Vec<ItemSummary> {
    let query = query.trim().to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    let mut found: Vec<_> = items
        .iter()
        .filter_map(|item| Some((rank(item, &query, &words)?, item)))
        .collect();
    found.sort_by_cached_key(|(rank, item)| (*rank, item.name.to_lowercase(), item.id.clone()));
    found.into_iter().map(|(_, item)| item.clone()).collect()
}

/// Lower is better; `None` if a word is nowhere.
fn rank(item: &ItemSummary, query: &str, words: &[&str]) -> Option<u8> {
    let name = item.name.to_lowercase();
    let others: Vec<_> = item
        .urls
        .iter()
        .chain(&item.username)
        .chain(&item.folder)
        .map(|text| text.to_lowercase())
        .collect();
    let in_others = |word: &&str| others.iter().any(|text| text.contains(word));
    if !words
        .iter()
        .all(|word| name.contains(word) || in_others(word))
    {
        return None;
    }
    Some(if name == query || item.id == query {
        0
    } else if name.starts_with(query) {
        1
    } else if words.iter().all(|word| name.contains(word)) {
        2
    } else {
        3
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ItemKind;

    fn item(name: &str, username: &str, url: &str, folder: &str) -> ItemSummary {
        let some = |text: &str| (!text.is_empty()).then(|| text.to_string());
        ItemSummary {
            id: name.to_lowercase(),
            name: name.into(),
            kind: ItemKind::Login,
            username: some(username),
            urls: some(url).into_iter().collect(),
            folder: some(folder),
        }
    }

    #[test]
    fn every_word_has_to_match_somewhere() {
        let items = [
            item("My GitHub", "me@example.com", "https://github.com", "Work"),
            item("GitHub", "bot", "https://github.com", ""),
            item("GitHub Enterprise", "", "", ""),
            item("Mirror", "", "https://github.com/mirror", ""),
            item("Bank", "me@example.com", "", ""),
        ];
        let names = |query: &str| -> Vec<String> {
            search(&items, query).into_iter().map(|i| i.name).collect()
        };
        assert_eq!(
            names("github"),
            ["GitHub", "GitHub Enterprise", "My GitHub", "Mirror"]
        );
        assert_eq!(names("GITHUB me@example"), ["My GitHub"]);
        assert_eq!(names("work"), ["My GitHub"]);
        assert!(names("github nothing").is_empty());
        assert_eq!(names(" ").len(), 5);
    }
}
