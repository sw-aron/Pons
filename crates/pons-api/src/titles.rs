//! Short one-line titles from long intents (L114): GitHub refuses a pull
//! request title over 256 characters.

/// The longest title Pons writes, in characters (the "…" included).
pub(crate) const MAX_TITLE: usize = 200;

/// `text`'s first line, cut after the last whole word that fits in `max`
/// characters, with "…" when cut. A single word longer than that is cut hard.
pub(crate) fn short_title(text: &str, max: usize) -> String {
    let line = text.trim().lines().next().unwrap_or("").trim_end();
    if line.chars().count() <= max {
        return line.to_owned();
    }
    // Leave room for the "…".
    let end = line
        .char_indices()
        .nth(max.saturating_sub(1))
        .map_or(line.len(), |(i, _)| i);
    let mut cut = &line[..end];
    if !line[end..].starts_with(char::is_whitespace)
        && let Some(space) = cut.rfind(char::is_whitespace)
    {
        cut = &cut[..space];
    }
    format!("{}…", cut.trim_end())
}

/// A lane's intent for an agent's task: a task that already is one short line
/// stays as it is; a longer one becomes the first sentence of its first line,
/// cut like [`short_title`].
pub(crate) fn short_intent(task: &str) -> String {
    let task = task.trim();
    if !task.contains('\n') && task.chars().count() <= MAX_TITLE {
        return task.to_owned();
    }
    let line = task.lines().next().unwrap_or("").trim_end();
    // A sentence ends at ".", "!" or "?" before a space, so "src/lib.rs" and
    // "0.2.8" don't end one; nor do "e.g." and "i.e.".
    let sentence = line
        .char_indices()
        .find(|&(i, c)| {
            let head = &line[..i + c.len_utf8()];
            matches!(c, '.' | '!' | '?')
                && line[head.len()..].starts_with(char::is_whitespace)
                && !head.ends_with("e.g.")
                && !head.ends_with("i.e.")
        })
        .map_or(line, |(i, c)| &line[..i + c.len_utf8()]);
    short_title(sentence, MAX_TITLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_titles_are_untouched() {
        assert_eq!(short_title("Add login", MAX_TITLE), "Add login");
        assert_eq!(short_title("Add login\n\nWhy.", MAX_TITLE), "Add login");
        let exact = "x".repeat(MAX_TITLE);
        assert_eq!(short_title(&exact, MAX_TITLE), exact);
    }

    #[test]
    fn long_titles_are_cut_at_a_word_boundary() {
        assert_eq!(short_title("one two three", 10), "one two…");
        // A word ending exactly where the room does is kept.
        assert_eq!(short_title("one two three", 8), "one two…");
        assert_eq!(short_title("one two three", 7), "one…");
        let title = short_title(&"word ".repeat(100), MAX_TITLE);
        assert!(title.chars().count() <= MAX_TITLE);
        assert!(title.ends_with("word…"));
        // Characters, not bytes.
        assert_eq!(short_title("éé éé éé", 6), "éé éé…");
    }

    #[test]
    fn a_huge_word_is_cut_hard() {
        let title = short_title(&"é".repeat(500), MAX_TITLE);
        assert_eq!(title, format!("{}…", "é".repeat(MAX_TITLE - 1)));
    }

    #[test]
    fn long_tasks_become_their_first_sentence() {
        assert_eq!(short_intent(" Fix a. Then b. "), "Fix a. Then b.");
        assert_eq!(
            short_intent("Sign src/lib.rs for 0.2.8, e.g. on CI. Then:\n- more"),
            "Sign src/lib.rs for 0.2.8, e.g. on CI."
        );
        assert_eq!(short_intent("Fix signing\n\nDetails. More."), "Fix signing");
        let long = format!("{}end", "word ".repeat(100));
        assert_eq!(short_intent(&long), short_title(&long, MAX_TITLE));
    }
}
