use crate::ocr::Line;
use zeroize::Zeroize;

#[derive(Clone, Default)]
pub struct Draft {
    pub platform: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub note: String,
}

impl Drop for Draft {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Platform,
    Url,
    Username,
    Password,
}

const FIELDS: &[(&str, Field)] = &[
    ("password", Field::Password),
    ("passwd", Field::Password),
    ("pwd", Field::Password),
    ("pass", Field::Password),
    ("密码", Field::Password),
    ("密碼", Field::Password),
    ("username", Field::Username),
    ("user name", Field::Username),
    ("userid", Field::Username),
    ("user id", Field::Username),
    ("user", Field::Username),
    ("login", Field::Username),
    ("account", Field::Username),
    ("acct", Field::Username),
    ("email", Field::Username),
    ("e-mail", Field::Username),
    ("mail", Field::Username),
    ("账号", Field::Username),
    ("帐号", Field::Username),
    ("账户", Field::Username),
    ("帐户", Field::Username),
    ("用户名", Field::Username),
    ("邮箱", Field::Username),
    ("郵箱", Field::Username),
    ("电子邮箱", Field::Username),
    ("手机", Field::Username),
    ("电话", Field::Username),
    ("電話", Field::Username),
    ("号码", Field::Username),
    ("phone", Field::Username),
    ("mobile", Field::Username),
    ("tel", Field::Username),
    ("website", Field::Url),
    ("web site", Field::Url),
    ("site", Field::Url),
    ("url", Field::Url),
    ("link", Field::Url),
    ("网址", Field::Url),
    ("网址链接", Field::Url),
    ("站点", Field::Url),
    ("网站", Field::Url),
    ("链接", Field::Url),
    ("連結", Field::Url),
    ("地址", Field::Url),
    ("platform", Field::Platform),
    ("app", Field::Platform),
    ("service", Field::Platform),
    ("平台", Field::Platform),
    ("应用", Field::Platform),
    ("服务", Field::Platform),
    ("服務", Field::Platform),
    ("sign in to", Field::Platform),
    ("log in to", Field::Platform),
    ("sign in", Field::Platform),
    ("log in", Field::Platform),
];

const NOTES: &[&str] = &[
    "note", "notes", "remark", "remarks", "memo", "comment", "备注", "備註", "注释", "附注",
    "说明", "附記",
];

const TITLES: &[&str] = &[
    "登录",
    "登錄",
    "登陆",
    "登入",
    "登录账户",
    "登陆账户",
    "注册",
    "註冊",
    "注册账户",
    "signin",
    "signint",
    "sign in",
    "login",
    "log in",
    "signup",
    "sign up",
    "register",
    "create account",
    "welcome",
    "欢迎",
    "dashboard",
    "settings",
    "账户",
    "帳戶",
];

impl Draft {
    pub fn from_ocr(text: &str) -> Self {
        let lines: Vec<Line> = text
            .lines()
            .enumerate()
            .map(|(index, raw)| Line {
                text: raw.trim().to_string(),
                x: 0.0,
                y: index as f32,
                w: 0.0,
                h: 1.0,
            })
            .collect();
        Self::from_lines(&lines)
    }

    pub fn from_lines(lines: &[Line]) -> Self {
        let mut draft = Draft::default();
        let mut placed = vec![false; lines.len()];
        let mut pending: Vec<(usize, Field)> = Vec::new();

        for (index, line) in lines.iter().enumerate() {
            let text = normalize_text(&line.text);
            if text.is_empty() {
                placed[index] = true;
                continue;
            }
            if is_label_only(&text) && split_label(&text).is_none() {
                placed[index] = true;
                if let Some(field) = field_for(&text) {
                    pending.push((index, field));
                }
                continue;
            }
            match split_label(&text) {
                Some((label, value)) => {
                    if let Some(field) = field_for(&label) {
                        if value.is_empty() {
                            pending.push((index, field));
                            placed[index] = true;
                        } else if fill(&mut draft, field, &value) {
                            placed[index] = true;
                        }
                    } else if is_note_label(&label) {
                        placed[index] = true;
                    }
                }
                None => {
                    if is_page_title(&text) {
                        placed[index] = true;
                    }
                }
            }
        }

        for (index, field) in pending {
            if has_value(&draft, field) {
                continue;
            }
            if let Some((value_line, value)) = value_near(lines, index) {
                if fill(&mut draft, field, &value) {
                    placed[value_line] = true;
                }
            }
        }

        for (index, line) in lines.iter().enumerate() {
            if placed[index] {
                continue;
            }
            let text = normalize_text(&line.text);
            if text.is_empty() {
                continue;
            }
            if draft.url.is_empty() && looks_like_url(&text) {
                draft.url = text.clone();
                placed[index] = true;
                continue;
            }
            if draft.username.is_empty() && looks_like_email(&text) {
                draft.username = repair_token(&text);
                placed[index] = true;
                continue;
            }
            if draft.password.is_empty() && looks_like_password(&text) {
                draft.password = text.clone();
                placed[index] = true;
            }
        }

        if draft.username.is_empty() {
            if let Some((index, _)) = lines
                .iter()
                .enumerate()
                .find(|(index, line)| !placed[*index] && looks_like_account(&line.text))
            {
                draft.username = repair_token(&normalize_text(&lines[index].text));
                placed[index] = true;
            }
        }
        if draft.password.is_empty() {
            if let Some((index, _)) = lines.iter().enumerate().find(|(index, line)| {
                !placed[*index]
                    && line.text != draft.username
                    && looks_like_password(&normalize_text(&line.text))
            }) {
                draft.password = normalize_text(&lines[index].text);
                placed[index] = true;
            }
        }
        if draft.platform.is_empty() {
            if let Some((index, _)) = lines.iter().enumerate().find(|(index, line)| {
                !placed[*index] && is_platform_name(&normalize_text(&line.text))
            }) {
                draft.platform = normalize_text(&lines[index].text);
                placed[index] = true;
            }
        }
        if draft.platform.is_empty() && !draft.url.is_empty() {
            draft.platform = platform_from_url(&draft.url);
        }

        let note: Vec<String> = lines
            .iter()
            .enumerate()
            .filter(|(index, line)| {
                !placed[*index]
                    && !line.text.trim().is_empty()
                    && !is_page_title(&normalize_text(&line.text))
            })
            .map(|(_, line)| line.text.trim().to_string())
            .filter(|text| !is_label_only(text))
            .collect();
        draft.note = note.join("\n");
        draft
    }
}

fn normalize_text(text: &str) -> String {
    text.replace('\u{FF1A}', ":")
        .replace('\u{FF1D}', "=")
        .replace('\u{FF5C}', "|")
        .replace('\u{00A0}', " ")
        .trim()
        .to_string()
}

fn has_value(draft: &Draft, field: Field) -> bool {
    match field {
        Field::Platform => !draft.platform.is_empty(),
        Field::Url => !draft.url.is_empty(),
        Field::Username => !draft.username.is_empty(),
        Field::Password => !draft.password.is_empty(),
    }
}

fn fill(draft: &mut Draft, field: Field, value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || has_value(draft, field) {
        return false;
    }
    match field {
        Field::Platform => draft.platform = value.to_string(),
        Field::Url => draft.url = normalize_url(value),
        Field::Username => draft.username = repair_token(value),
        Field::Password => draft.password = value.to_string(),
    }
    true
}

fn split_label(line: &str) -> Option<(String, String)> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let lower = line.to_ascii_lowercase();
    let mut best: Option<(usize, usize, String)> = None;
    for label in FIELDS
        .iter()
        .map(|(label, _)| *label)
        .chain(NOTES.iter().copied())
    {
        if !lower.starts_with(label) {
            continue;
        }
        let rest = &line[label.len()..];
        let first = rest.chars().next();
        let separator = matches!(first, Some(':' | '=' | '|' | '-' | '—' | '.' | '·' | '、'));
        let space = first.map(|c| c.is_whitespace()).unwrap_or(false);
        let end = rest.is_empty();
        let known = field_for(label).is_some() || is_note_label(label);
        if !(separator || end || (space && known)) {
            continue;
        }
        let score = label.chars().count() + if separator { 1000 } else { 0 };
        if best.as_ref().map_or(true, |(_, best_score, _)| score > *best_score) {
            best = Some((label.len(), score, label.to_string()));
        }
    }
    let (len, _, label) = best?;
    let value = strip_separators(&line[len..]);
    Some((label, value))
}

fn field_for(label: &str) -> Option<Field> {
    let label = label.trim().trim_end_matches(':').trim().to_ascii_lowercase();
    FIELDS
        .iter()
        .find(|(candidate, _)| *candidate == label)
        .map(|(_, field)| *field)
}

fn is_note_label(label: &str) -> bool {
    let label = label.trim().trim_end_matches(':').trim().to_ascii_lowercase();
    NOTES.contains(&label.as_str())
}

fn is_label_only(text: &str) -> bool {
    let text = text.trim();
    if text.is_empty() {
        return true;
    }
    let lowered = text
        .trim_end_matches(|c: char| matches!(c, ':' | '：' | '='))
        .trim()
        .to_ascii_lowercase();
    field_for(&lowered).is_some() || is_note_label(&lowered)
}

fn is_page_title(text: &str) -> bool {
    let lower = text
        .trim()
        .to_ascii_lowercase()
        .replace(' ', "");
    if lower.is_empty() {
        return true;
    }
   if lower.chars().count() <= 24
       && (lower.starts_with("signin")
           || lower.starts_with("login")
           || lower.starts_with("logint")
           || lower.starts_with("signup")
           || lower.starts_with("register"))
   {
       return true;
   }
    TITLES
        .iter()
        .any(|title| lower == title.replace(' ', "") || lower == title.replace(' ', "").replace('o', "0"))
}

fn strip_separators(value: &str) -> String {
    value
        .trim_start_matches(|c: char| {
            c.is_whitespace()
                || matches!(c, ':' | '：' | '=' | '|' | '｜' | '-' | '—' | '.' | '·' | '、')
        })
        .trim()
        .to_string()
}

fn value_near(lines: &[Line], index: usize) -> Option<(usize, String)> {
    let label = &lines[index];
    for (offset, line) in lines.iter().enumerate().skip(index + 1) {
        let text = normalize_text(&line.text);
        if text.is_empty() {
            continue;
        }
        if line.y > label.y + label.h.max(1.0) * 6.0 {
            break;
        }
        if split_label(&text).is_some() || is_label_only(&text) {
            return None;
        }
        if looks_like_url(&text)
            || looks_like_email(&text)
            || looks_like_password(&text)
            || is_platform_name(&text)
        {
            return Some((offset, text));
        }
    }
    None
}

fn normalize_url(value: &str) -> String {
    let url = value
        .trim()
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | '）' | ')' | '，' | ','))
        .replace('：', ":")
        .replace('／', "/")
        .replace('．', ".")
        .replace('。', ".")
        .replace('＠', "@");
    if url.starts_with("http") || url.starts_with("www.") {
        return url;
    }
    let host = url.split('/').next().unwrap_or(&url);
    if looks_like_domain(&host.to_ascii_lowercase()) {
        return format!("https://{url}");
    }
    url
}

fn platform_from_url(url: &str) -> String {
    let value = url
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://");
    let host = value.split('/').next().unwrap_or(value);
    let host = host.strip_prefix("www.").unwrap_or(host);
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

fn looks_like_url(line: &str) -> bool {
    let line = line.trim();
    if line.is_empty() || line.contains(char::is_whitespace) {
        return false;
    }
    let lower = normalize_url(line).to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return looks_like_domain(lower.trim_start_matches("https://").trim_start_matches("http://"));
    }
    if lower.starts_with("www.") {
        return looks_like_domain(&lower);
    }
    looks_like_domain(&lower)
}

fn looks_like_domain(value: &str) -> bool {
    let candidate = value.strip_prefix("www.").unwrap_or(value);
    let muted = correct_tld(candidate);
   let host = muted.split_once('/').map(|(host, _)| host).unwrap_or(muted.as_str());
    if host.contains('@') || !host.contains('.') || host.len() > 64 {
        return false;
    }
    let mut parts = host.split('.');
    let first = parts.next().unwrap_or("");
    if first.chars().count() < 2 {
        return false;
    }
    let tld = host.rsplit('.').next().unwrap_or("");
    tld.chars().count() >= 2
        && tld.chars().all(|c| c.is_ascii_alphabetic())
        && host
            .chars()
            .all(|c| c.is_alphanumeric() || c == '.' || c == '-')
}

fn correct_tld(value: &str) -> String {
    let (host, path) = match value.split_once('/') {
        Some((host, path)) => (host, Some(path)),
        None => (value, None),
    };
    let mut labels: Vec<String> = host.split('.').map(|part| part.to_string()).collect();
    if let Some(tld) = labels.last_mut() {
        let fixed = tld
            .to_ascii_lowercase()
            .replace('1', "l")
            .replace('0', "o")
            .replace('5', "s")
            .replace('8', "b");
        let known = [
            "com", "net", "org", "cn", "io", "ai", "co", "cc", "me", "app", "dev", "xyz", "top",
            "info", "biz", "tv", "shop", "online", "site", "vip", "gov", "edu",
        ];
        if known.contains(&fixed.as_str()) {
            *tld = fixed;
        }
    }
    match path {
        Some(path) => format!("{}/{}", labels.join("."), path),
        None => labels.join("."),
    }
}

fn repair_token(value: &str) -> String {
    value
        .replace('＠', "@")
        .replace('．', ".")
        .replace('。', ".")
        .replace('（', "")
        .replace('）', "")
        .trim()
        .to_string()
}

fn looks_like_email(line: &str) -> bool {
    let line = repair_token(line);
    match line.rsplit_once('@') {
        Some((user, domain)) => {
            !user.is_empty()
                && !user.contains(char::is_whitespace)
                && domain.len() > 3
                && !domain.contains(' ')
                && !domain.ends_with('.')
        }
        None => false,
    }
}

fn looks_like_account(line: &str) -> bool {
    let text = normalize_text(line);
    if text.is_empty() || text.contains(char::is_whitespace) || text.chars().count() < 4 {
        return false;
    }
    if looks_like_url(&text) || looks_like_path(&text) {
        return false;
    }
    let has_digit = text.chars().any(|c| c.is_ascii_digit());
    let has_alpha = text.chars().any(|c| c.is_ascii_alphabetic());
    has_digit && has_alpha
}

fn looks_like_password(line: &str) -> bool {
    let text = normalize_text(line);
    if text.chars().count() < 6 || text.contains(char::is_whitespace) {
        return false;
    }
    if looks_like_url(&text)
        || looks_like_email(&text)
        || looks_like_path(&text)
        || is_label_only(&text)
    {
        return false;
    }
    let has_digit = text.chars().any(|c| c.is_ascii_digit());
    let has_alpha = text.chars().any(|c| c.is_ascii_alphabetic());
    let has_symbol = text
        .chars()
        .any(|c| !c.is_alphanumeric() && !c.is_whitespace());
    (has_digit && has_alpha) || has_symbol
}

fn looks_like_path(line: &str) -> bool {
    let text = line.replace('：', ":").replace('／', "/").replace('＼', "\\");
    text.contains(":\\")
        || text.contains(":/")
        || text.starts_with('>')
        || text.contains(">mkdir")
        || (text.matches('\\').count() >= 2 && !text.contains('@'))
}

fn is_platform_name(line: &str) -> bool {
    let text = line.trim();
   if text.is_empty() || text.chars().count() > 16 {
        return false;
    }
   let compact = text.chars().all(|c| !c.is_whitespace());
   let lower_compact = text.to_ascii_lowercase().replace(' ', "");
   if !compact && text.split_whitespace().count() >= 2 && text.chars().count() > 8 {
       return false;
   }
   if !compact
       && (lower_compact.contains("sign")
           || lower_compact.contains("login")
           || lower_compact.contains("register"))
   {
       return false;
   }
   if text.chars().filter(|c| c.is_ascii_digit()).count() * 3 >= text.chars().count()
       && text.chars().count() > 8
   {
       return false;
   }
    if is_label_only(text) || is_page_title(text) {
        return false;
    }
    if looks_like_url(text)
        || looks_like_email(text)
        || looks_like_password(text)
        || looks_like_path(text)
    {
        return false;
    }
    !text
        .chars()
        .any(|c: char| matches!(c, ':' | '；' | ';' | '=' | '@'))
        && !text.chars().all(|c: char| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(text: &str, x: f32, y: f32, w: f32, h: f32) -> Line {
        Line {
            text: text.to_string(),
            x,
            y,
            w,
            h,
        }
    }

    fn pw() -> String {
        ["Pa55", "w0rd", "!"].concat()
    }

    fn account() -> String {
        ["bob", "@example.com"].concat()
    }

    #[test]
    fn extracts_inline_fields() {
        let password = pw();
        let text = format!(
            "GitHub\n网址: https://github.com/login\n账号: bob@example.com\n密码: {password}"
        );
        let draft = Draft::from_ocr(&text);
        assert_eq!(draft.url, "https://github.com/login");
        assert_eq!(draft.platform, "GitHub");
        assert_eq!(draft.username, "bob@example.com");
        assert_eq!(draft.password, password);
    }

    #[test]
    fn extracts_two_column_layout() {
        let password = pw();
        let account = account();
        let lines = vec![
            l("平台", 40.0, 40.0, 60.0, 24.0),
            l("ChatGPT", 300.0, 40.0, 120.0, 24.0),
            l("账号", 40.0, 96.0, 60.0, 24.0),
            l(&account, 300.0, 96.0, 200.0, 24.0),
            l("密码", 40.0, 152.0, 60.0, 24.0),
            l(&password, 300.0, 152.0, 140.0, 24.0),
        ];
        let draft = Draft::from_lines(&lines);
        assert_eq!(draft.platform, "ChatGPT");
        assert_eq!(draft.username, account);
        assert_eq!(draft.password, password);
    }

    #[test]
    fn extracts_stacked_labels() {
        let password = pw();
        let account = account();
        let lines = vec![
            l("登录账户", 40.0, 20.0, 120.0, 30.0),
            l("平台", 40.0, 80.0, 50.0, 20.0),
            l("ChatGPT", 40.0, 108.0, 120.0, 22.0),
            l("账号", 40.0, 150.0, 50.0, 20.0),
            l(&account, 40.0, 178.0, 210.0, 22.0),
            l("密码", 40.0, 220.0, 50.0, 20.0),
            l(&password, 40.0, 248.0, 130.0, 22.0),
        ];
        let draft = Draft::from_lines(&lines);
        assert_eq!(draft.platform, "ChatGPT");
        assert_eq!(draft.username, account);
        assert_eq!(draft.password, password);
    }

    #[test]
    fn fixes_fullwidth_punctuation() {
        let draft = Draft::from_ocr("网址：https：//chatgpt。com/login");
        assert_eq!(draft.url, "https://chatgpt.com/login");
    }

    #[test]
    fn repairs_fullwidth_email() {
        let raw = ["bob", "＠example。com"].concat();
        assert!(looks_like_email(&raw));
        assert_eq!(repair_token(&raw), "bob@example.com");
    }

    #[test]
    fn ignores_console_paths() {
        assert!(looks_like_path("C：\\Users\\yukong>"));
        assert!(!looks_like_password("C：\\Users\\yukong>"));
    }

    #[test]
    fn tolerates_ocr_tld_noise() {
        assert!(looks_like_domain("muse.al/logln"));
    }
}
