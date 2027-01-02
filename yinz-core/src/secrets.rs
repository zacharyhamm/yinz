//! Secret-only redaction for durable previews; preserves paths and hostnames.
pub const GITHUB_TOKEN_PATTERN: &str = r"\b(?:ghp|gho|ghs|ghu|ghr)_[A-Za-z0-9_]{36,}\b";
pub const AWS_KEY_PATTERN: &str = r"\b(?:AKIA|ASIA)[A-Z0-9]{16}\b";
use regex::Regex;
use std::sync::LazyLock;

// These are the secret-only recognition rules used by the issue-report redactor.
// Deliberately exclude its hostname, path, email, long-hex and generic base64 rules.
static SECRETS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    // The single-value rule at the end would keep all but the first part of these header values.
    // Each header rule keeps the text after the credential. All but the list rule also keep the
    // closing quote. Quotes may carry the escapes of a surrounding JSON string or shell command.
    let authorization = r"(?i-u:\b[A-Z0-9_]*AUTHORIZATION[A-Z0-9_]*)";
    let cookie_name = r"(?i-u:\b[A-Z0-9_]*COOKIE[A-Z0-9_]*)";
    let escaped = r#"(?:\\+["'])?"#;
    // A header dump can print the values as a list, such as `Authorization:[Basic abc]` or
    // `"Set-Cookie": ["a=b", "c=d"]`. Remove the whole list. It may continue on another line only
    // after a bracket or comma.
    let list = format!(
        r#"(?:{authorization}|{cookie_name})\\*["']?\s*[=:]\s*\[\s*(?:"[^"\n]*"|'[^'\n]*'|,\s*|[^\]\n])*(?:\s*\][A-Za-z0-9_+/=.-]*)?"#
    );
    // Schemes followed by `name=value` parameters. A plain quote before the scheme says where the
    // value ends, whatever the parameters look like. Otherwise they are separated by commas.
    let value = r#"(?:\\*"(?:[^"\\\n]|\\+[^"\\\n])*(?:\\*")?|(?:[^\s,"'`\\]|\\+[^\s,"'`\\])*)"#;
    let first = r"(?i-u:(?:Digest|OAuth|AWS4-HMAC-SHA256)[ \t]+[A-Z0-9_-]+|Token[ \t]+token)=";
    let parameters = format!(
        r#"{authorization}\\*["']?\s*[=:]\s*(?:"{first}(?:\\.|[^"\\\n])*|'{first}(?:\\.|[^'\\\n])*|{escaped}{first}{value}(?:[ \t]*,[ \t]*[A-Za-z0-9_-]+={value})*)"#
    );
    // Schemes followed by one token or a command substitution, which can hold another one.
    let scheme = format!(
        r#"{authorization}{escaped}\s*[=:]\s*{escaped}(?i-u:Basic|Token|ApiKey|Negotiate|NTLM|OAuth)[ \t]+(?:\$\((?:[^()\n]|\([^()\n]*\))*\)?|`[^`\n]*`|[^\s"'`\\]+)"#
    );
    // `name=value` pairs and `Set-Cookie` attributes, separated by semicolons, and whatever follows
    // them without a space, such as an escaped `\;` in a shell. A space ends the cookie, so that
    // commands after it stay. Only the date in `Expires` can contain spaces.
    let pair = r#"[^\s:;=,"'`\\]+=(?:\\*"[^"\s\\;]*\\*"|[^\s;"'`\\]*)"#;
    let attribute =
        r"(?i-u:(?:Expires=[A-Z]+,[ A-Z0-9:-]+(?:GMT|UTC)|Secure|HttpOnly|Partitioned)\b)";
    let cookie = format!(
        r#"{cookie_name}{escaped}\s*:\s*{escaped}{pair}(?:;[ \t]*(?:{attribute}|{pair}))*;?(?:\\*[^\s"'`\\])*"#
    );
    // One value of any other credential, which may be a byte string such as `b'abc'`. An unquoted
    // value cannot follow `::`, which is part of a path such as `oauth2::basic`.
    let single = r#"(?i-u)\b[A-Za-z0-9_]*(?:PASSWORD|SECRET|TOKEN|API_KEY|APIKEY|PRIVATE_KEY|ACCESS_KEY|AUTH|COOKIE)[A-Za-z0-9_]*(?u-i)\\*["']?\s*(?:(?:=|:\s)[\s:]*|:)(?:b?\\*"[^"\n]*"|b?\\*'[^'\n]*'|`[^`\n]*`|[^\s"'`:][^\s"'`]*)"#;
    [
        &list,
        r"(?s)-----BEGIN (?:[A-Z]+ )?PRIVATE KEY-----.*?(?:-----END (?:[A-Z]+ )?PRIVATE KEY-----|$)",
        AWS_KEY_PATTERN,
        GITHUB_TOKEN_PATTERN,
        r"(?i-u)\b(?:sk|pk|rk|ak|key|token|secret)[-_][a-zA-Z0-9_\-]{20,}\b",
        r"(?i-u)\bBearer[ \t]+[A-Za-z0-9_\-.~+/]+=*",
        &parameters,
        &scheme,
        &cookie,
        single,
        r"[a-zA-Z][a-zA-Z0-9+.-]*://[^\s/@]+:[^\s/@]+@",
    ].into_iter().map(|pattern| Regex::new(pattern).expect("constant credential pattern")).collect()
});

pub fn redact_secrets(text: &str) -> String {
    SECRETS.iter().fold(text.to_owned(), |text, pattern| {
        pattern.replace_all(&text, "[REDACTED]").into_owned()
    })
}
