//! Finding things by a few of their letters, accents and capitals aside.

/// `c` without accent nor capital.
fn fold(c: char) -> char {
    match c {
        'à' | 'â' | 'ä' | 'á' | 'ã' | 'å' | 'À' | 'Â' | 'Ä' | 'Á' | 'Ã' | 'Å' => 'a',
        'ç' | 'Ç' => 'c',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'î' | 'ï' | 'í' | 'ì' | 'Î' | 'Ï' | 'Í' | 'Ì' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ô' | 'ö' | 'ó' | 'ò' | 'õ' | 'Ô' | 'Ö' | 'Ó' | 'Ò' | 'Õ' => 'o',
        'ù' | 'û' | 'ü' | 'ú' | 'Ù' | 'Û' | 'Ü' | 'Ú' => 'u',
        'ÿ' | 'ý' => 'y',
        '’' => '\'',
        _ => c.to_lowercase().next().unwrap_or(c),
    }
}

/// How well `query` designates `text`: `None` if it does not, or else the higher
/// the better. Each word of the query must be found, its letters in order; best
/// at the beginning of words and next to each other.
#[must_use]
pub fn score(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.chars().map(fold).collect();
    let mut total = 0;
    for word in query.split_whitespace() {
        let word: Vec<char> = word.chars().map(fold).collect();
        total += (0..text.len())
            .filter(|i| text[*i] == word[0])
            .filter_map(|i| score_from(&word, &text, i))
            .max()?;
    }
    // Between equals, the shortest.
    Some(total * 100 - text.len().min(99) as i32)
}

/// The score of `word` found from position `start` of `text`, which has its
/// first letter.
fn score_from(word: &[char], text: &[char], start: usize) -> Option<i32> {
    let begins = |i: usize| i == 0 || !text[i - 1].is_alphanumeric();
    let mut at = start;
    let mut score = if begins(start) { 8 } else { 0 };
    for c in &word[1..] {
        // A word begun again there is better than the next occurrence.
        let next = (at + 1..text.len()).find(|i| text[*i] == *c)?;
        let next = if next == at + 1 {
            score += 4;
            next
        } else if let Some(i) = (next..text.len()).find(|i| text[*i] == *c && begins(*i)) {
            score += 3;
            i
        } else {
            score -= 2;
            next
        };
        at = next;
    }
    Some(score)
}

/// The indices of the `texts` that match, best first; in their order for an
/// empty query.
pub fn rank<T: AsRef<str>>(query: &str, texts: impl IntoIterator<Item = T>) -> Vec<usize> {
    let mut found: Vec<(usize, i32)> = texts
        .into_iter()
        .enumerate()
        .filter_map(|(i, t)| {
            if query.trim().is_empty() {
                return Some((i, 0));
            }
            score(query, t.as_ref()).map(|s| (i, s))
        })
        .collect();
    found.sort_by_key(|(i, s)| (std::cmp::Reverse(*s), *i));
    found.into_iter().map(|(i, _)| i).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn best<'a>(query: &str, texts: &[&'a str]) -> Vec<&'a str> {
        rank(query, texts).into_iter().map(|i| texts[i]).collect()
    }

    #[test]
    fn finds_the_obvious_first() {
        let texts = [
            "Quitter le serveur",
            "Créer un salon",
            "Créer un serveur",
            "Se déconnecter",
            "général",
        ];
        assert_eq!(best("gen", &texts), ["général"]);
        assert_eq!(best("creer serv", &texts), ["Créer un serveur"]);
        assert_eq!(best("CS", &texts)[0], "Créer un salon");
        assert_eq!(best("dec", &texts)[0], "Se déconnecter");
        assert_eq!(best("", &texts), texts);
        assert!(best("zzz", &texts).is_empty());
        assert_eq!(
            best("serveur", &texts)[0],
            "Créer un serveur",
            "the shortest"
        );
    }
}
