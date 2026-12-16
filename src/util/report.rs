const DEFAULT_WIDTH: usize = 100;
const MIN_WIDTH: usize = 40;
const INDENT: &str = "  ";

pub fn terminal_width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|c| c.parse::<usize>().ok())
        .unwrap_or(DEFAULT_WIDTH)
        .clamp(MIN_WIDTH, DEFAULT_WIDTH)
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::<String>::new();
    for paragraph in text.split("\n") {
        let mut line = String::new();
        for word in paragraph.split_whitespace() {
            if !line.is_empty() && line.len() + 1 + word.len() > width {
                lines.push(std::mem::take(&mut line));
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

// Errors quote config values, and a config can come from someone else's repository: nothing in one
// may act on the terminal. Control characters (escape sequences start with one) and bidi overrides
// become '?'; line breaks and tabs stay.
fn printable(message: &str) -> String {
    message
        .chars()
        .map(|c| match c {
            '\n' | '\t' => c,
            '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}' => '?',
            c if c.is_control() => '?',
            c => c,
        })
        .collect()
}

// Splits an error message into a one-sentence headline and a wrapped, indented body.
pub fn split_error(message: &str, width: usize) -> (String, String) {
    let message = printable(message);
    let message = message.trim();
    let (headline, rest) = match message.split_once(". ") {
        Some((head, rest)) => (format!("{}.", head), rest.trim()),
        None => (message.to_string(), ""),
    };
    let body = wrap(rest, width.saturating_sub(INDENT.len()))
        .into_iter()
        .map(|l| match l.is_empty() {
            true => l,
            false => format!("{}{}", INDENT, l),
        })
        .collect::<Vec<_>>()
        .join("\n");
    (headline, body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headline_is_the_first_sentence_and_the_rest_wraps_indented() {
        let (head, body) = split_error(
            "This configuration requests privileged containers: dkr. A privileged container has \
             full access to the host. If you trust them, name them: ROOZ_ALLOW_PRIVILEGED=dkr.",
            50,
        );
        assert_eq!(
            head,
            "This configuration requests privileged containers: dkr."
        );
        assert!(body.lines().count() > 1);
        assert!(body.lines().all(|l| l.starts_with(INDENT) && l.len() <= 50));
        assert!(body.contains("ROOZ_ALLOW_PRIVILEGED=dkr."));
    }

    #[test]
    fn nothing_quoted_from_a_config_acts_on_the_terminal() {
        let (head, body) = split_error(
            "the work container forwards from '\u{1b}]52;c;cHduZWQ=\u{7}\u{1b}[2J\u{9b}31m\u{202e}x', \
             which is not a sidecar of this workspace. Fix it\nor not, and déjà vu",
            200,
        );
        let all = format!("{}{}", head, body);
        assert!(
            !all.chars()
                .any(|c| c.is_control() && c != '\n' || c == '\u{202e}'),
            "{:?}",
            all
        );
        assert!(
            head.contains("forwards from '?]52;c;cHduZWQ=??[2J?31m?x'"),
            "{}",
            head
        );
        assert!(body.contains("\n") && body.contains("déjà vu"), "{}", body);
    }

    #[test]
    fn single_sentence_has_no_body() {
        assert_eq!(
            split_error("Workspace not found", 80),
            ("Workspace not found".into(), "".into())
        );
    }

    #[test]
    fn long_words_are_never_split() {
        let url = "x".repeat(120);
        let (_, body) = split_error(&format!("Head. See {}", url), 60);
        assert!(body.contains(&url));
    }
}
