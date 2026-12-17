//! The HTML around a shared note, and the pages that are only a message.

use std::sync::OnceLock;

use sha2::{Digest, Sha256};

pub const STYLE: &str = include_str!("../../assets/share/style.css");

/// Changes whenever the style sheet does, so browsers can keep it for good.
pub fn style_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| hex::encode(&Sha256::digest(STYLE.as_bytes())[..6]))
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Year, month and day (UTC) of a time in milliseconds since the Unix epoch.
fn date(ms: i64) -> (i64, u32, u32) {
    // Days since the epoch to a civil date, after Howard Hinnant's algorithm.
    let days = ms.div_euclid(86_400_000) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn head(title: &str, root: &str) -> String {
    format!(
        concat!(
            "<!doctype html>\n<html>\n<head>\n",
            "<meta charset=\"utf-8\">\n",
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
            "<meta name=\"robots\" content=\"noindex, nofollow\">\n",
            "<meta name=\"referrer\" content=\"no-referrer\">\n",
            "<title>{title}</title>\n",
            "<link rel=\"stylesheet\" href=\"{root}_/style.css?v={version}\">\n",
            "</head>\n",
        ),
        title = escape(title),
        root = root,
        version = style_version(),
    )
}

/// A shared note. `fragment` is HTML and goes in as it is: scripts cannot run
/// on these pages whatever it holds, see the headers in [`super::site`].
/// `root` leads from the page's address to the top of the site.
pub fn note(title: &str, fragment: &str, updated: i64, root: &str) -> String {
    let (year, month, day) = date(updated);
    format!(
        concat!(
            "{head}<body>\n<div class=\"shell\">\n<main class=\"sheet\">\n<article>\n",
            "<header class=\"note-head\">\n<h1 class=\"note-title\">{title}</h1>\n",
            "<p class=\"note-meta\">Updated <time datetime=\"{year:04}-{month:02}-{day:02}\">{day} {name} {year}</time></p>\n",
            "</header>\n<div class=\"note-body\">\n{fragment}\n</div>\n",
            "</article>\n</main>\n</div>\n</body>\n</html>\n",
        ),
        head = head(title, root),
        title = escape(title),
        year = year,
        month = month,
        day = day,
        name = MONTHS[(month - 1) as usize],
        fragment = fragment,
    )
}

const MARK: &str = concat!(
    "<svg class=\"message-mark\" viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\" stroke-width=\"1.5\" ",
    "stroke-linecap=\"round\" stroke-linejoin=\"round\" aria-hidden=\"true\">",
    "<path d=\"M14 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V8z\"/>",
    "<path d=\"M14 3v5h5\"/><path d=\"m4 4 16 16\"/></svg>",
);

/// A page that only says something: a note that is not shared, a wrong address.
pub fn message(heading: &str, text: &str, root: &str) -> String {
    format!(
        concat!(
            "{head}<body>\n<div class=\"shell\">\n<main class=\"message\">\n{mark}\n",
            "<h1>{heading}</h1>\n<p>{text}</p>\n</main>\n</div>\n</body>\n</html>\n",
        ),
        head = head(heading, root),
        mark = MARK,
        heading = escape(heading),
        text = escape(text),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(date(0), (1970, 1, 1));
        assert_eq!(date(86_399_999), (1970, 1, 1));
        assert_eq!(date(951_782_400_000), (2000, 2, 29));
        assert_eq!(date(1_797_552_000_000), (2026, 12, 18));
        assert_eq!(date(-1), (1969, 12, 31));
    }

    #[test]
    fn the_title_cannot_break_out_of_the_page() {
        let html = note("</title><script>alert(1)</script>", "<p>text</p>", 0, "");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(html.contains("<p>text</p>"));
        assert!(html.contains("1 January 1970"));
    }
}
