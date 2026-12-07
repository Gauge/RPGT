use crate::codes::display_text;
use std::collections::HashMap;
use unicode_normalization::UnicodeNormalization;

/// chrF2 with case preserved and whitespace/control codes omitted. Effective
/// order skips n-gram orders that have no denominator in one of the strings.
pub fn score(answer: &str, reference: &str) -> f64 {
    let answer = characters(answer);
    let reference = characters(reference);
    let mut precision = 0.0;
    let mut recall = 0.0;
    let orders = answer.len().min(reference.len()).min(6);
    if orders == 0 {
        return 0.0;
    }
    for n in 1..=orders {
        let mut counts = HashMap::new();
        for gram in reference.windows(n) {
            *counts.entry(gram).or_insert(0usize) += 1;
        }
        let mut matches = 0;
        for gram in answer.windows(n) {
            if let Some(remaining) = counts.get_mut(gram).filter(|count| **count > 0) {
                matches += 1;
                *remaining -= 1;
            }
        }
        precision += matches as f64 / (answer.len() + 1 - n) as f64;
        recall += matches as f64 / (reference.len() + 1 - n) as f64;
    }
    precision /= orders as f64;
    recall /= orders as f64;
    if precision + recall == 0.0 {
        0.0
    } else {
        100.0 * 5.0 * precision * recall / (4.0 * precision + recall)
    }
}

fn characters(text: &str) -> Vec<char> {
    display_text(text)
        .nfc()
        .filter(|c| !c.is_whitespace())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn chrf2_matches_known_scores() {
        assert_eq!(score("Rune", "Rune"), 100.0);
        assert_eq!(score("甲", "乙"), 0.0);
        assert_eq!(score(r"\C[1]Café\C[0]", "Café"), 100.0);
        assert_eq!(score("", "Café"), 0.0);
        assert!((score("ab", "ac") - 25.0).abs() < 1e-12);
        assert!((score("aa", "a") - 83.333333333).abs() < 1e-8);
    }
}
