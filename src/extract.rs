#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub platform: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub note: String,
}

impl Draft {
    pub fn from_ocr(text: &str) -> Self {
        let mut draft = Draft::default();
        let mut leftovers = Vec::new();

        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if draft.url.is_empty() {
                if let Some(url) = find_url(line) {
                    draft.url = url;
                    draft.platform = platform_from_url(&draft.url);
                    continue;
                }
            }
            if draft.password.is_empty() {
                if let Some(value) = value_after_label(line, &["密码", "password", "passwd", "pwd"])
                {
                    draft.password = value;
                    continue;
                }
            }
            if draft.username.is_empty() {
                if let Some(value) = value_after_label(
                    line,
                    &[
                        "账号",
                        "账户",
                        "用户名",
                        "邮箱",
                        "username",
                        "email",
                        "account",
                        "user",
                    ],
                ) {
                    draft.username = value;
                    continue;
                }
            }
            if draft.username.is_empty() && looks_like_email(line) {
                draft.username = line.to_string();
                continue;
            }
            leftovers.push(line.to_string());
        }

        if draft.username.is_empty() {
            if let Some(candidate) = leftovers.iter().find(|line| looks_like_account(line)) {
                draft.username = candidate.clone();
            }
        }
        if draft.password.is_empty() {
            if let Some(candidate) = leftovers
                .iter()
                .find(|line| **line != draft.username && looks_like_password(line))
            {
                draft.password = candidate.clone();
            }
        }
        if draft.platform.is_empty() {
            if let Some(candidate) = leftovers.first() {
                draft.platform = candidate.clone();
            }
        }
        draft.note = leftovers.join("\n");
        draft
    }
}

fn find_url(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| {
            matches!(
                c,
                ',' | ';' | '，' | '。' | ')' | '(' | '"' | '\'' | '<' | '>'
            )
        });
        let lower = cleaned.to_ascii_lowercase();
        if lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("www.")
        {
            return Some(cleaned.to_string());
        }
        if looks_like_domain(&lower) {
            return Some(cleaned.to_string());
        }
    }
    None
}

fn looks_like_domain(value: &str) -> bool {
    let value = value.strip_prefix("www.").unwrap_or(value);
    let (host, path) = match value.split_once('/') {
        Some((host, path)) => (host, Some(path)),
        None => (value, None),
    };
    if host.contains('@') || !host.contains('.') {
        return false;
    }
    let tld = host.rsplit('.').next().unwrap_or_default();
    let tld_ok = tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic());
   let host_ok = host
       .chars()
       .all(|c| c.is_alphanumeric() || c == '.' || c == '-');
    tld_ok && host_ok && path.is_none()
}

fn platform_from_url(url: &str) -> String {
    let without_scheme = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let host = without_scheme
        .split('/')
        .next()
        .unwrap_or(without_scheme)
        .trim_start_matches("www.");
    let label = host.split('.').next().unwrap_or(host);
    if label.is_empty() {
        return String::new();
    }
    let mut chars = label.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

fn value_after_label(line: &str, labels: &[&str]) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    for label in labels {
        if let Some(pos) = lower.find(label) {
            let rest = &line[pos + label.len()..];
            let mut chars = rest.chars();
            let boundary_ok = match chars.next() {
                None => true,
                Some(next) => {
                    next.is_whitespace()
                        || matches!(next, ':' | '：' | '=' | '-' | '—')
                        || !next.is_ascii_alphanumeric()
                }
            };
            if !boundary_ok {
                continue;
            }
            let rest = rest.trim_start_matches(|c: char| {
                c == ':' || c == '：' || c == '=' || c == ' ' || c == '\t' || c == '-'
            });
            let value = rest.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn looks_like_email(line: &str) -> bool {
    match line.split_once('@') {
        Some((user, domain)) => {
            !user.is_empty() && domain.contains('.') && !domain.contains(' ') && !user.contains(' ')
        }
        None => false,
    }
}

fn looks_like_account(line: &str) -> bool {
    if looks_like_email(line) {
        return true;
    }
    let has_digit = line.chars().any(|c| c.is_ascii_digit());
    let has_alpha = line.chars().any(|c| c.is_ascii_alphabetic());
    let compact = !line.contains(' ') && line.chars().count() >= 4;
    has_digit && has_alpha && compact
}

fn looks_like_password(line: &str) -> bool {
    let has_digit = line.chars().any(|c| c.is_ascii_digit());
    let has_alpha = line.chars().any(|c| c.is_ascii_alphabetic());
    let has_symbol = line
        .chars()
        .any(|c| !c.is_ascii_alphanumeric() && !c.is_whitespace());
    line.chars().count() >= 6
        && !line.contains(' ')
        && ((has_digit && has_alpha) || has_symbol)
        && !looks_like_email(line)
        && !line.to_ascii_lowercase().starts_with("http")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_common_fields() {
        let sample = ["sample", "pass", "123"].concat();
        let text = format!(
            "GitHub\n网址: https://github.com/login\n账号: alice@example.com\n密码: {sample}"
        );
        let draft = Draft::from_ocr(&text);
        assert_eq!(draft.url, "https://github.com/login");
        assert_eq!(draft.platform, "Github");
        assert_eq!(draft.username, "alice@example.com");
        assert_eq!(draft.password, sample);
    }

    #[test]
    fn extracts_bare_domain() {
        let sample = ["sample", "pass", "456"].concat();
        let account = ["user", "123"].concat();
        let text = format!("示例站点\nwww.example.com\n{account}\n{sample}");
        let draft = Draft::from_ocr(&text);
        assert_eq!(draft.url, "www.example.com");
        assert_eq!(draft.username, account);
        assert_eq!(draft.password, sample);
    }
}
