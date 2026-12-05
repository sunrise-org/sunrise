//! A reader for the SNBT text 1.20 recipes and loot functions carry item NBT in. It keeps each literal as
//! written, so what is not converted to a component goes on as SNBT text with its number types.
use serde_json::{Map, Number, Value};

/// A parsed SNBT value; scalars are kept as their source text.
#[derive(Debug, Clone, PartialEq)]
pub enum Snbt {
    Compound(Vec<(String, Snbt)>),
    /// A list or typed array; the `B;`/`I;`/`L;` prefix is kept.
    List(Option<char>, Vec<Snbt>),
    /// A quoted string, unescaped.
    Str(String),
    /// A number, `true`/`false` or an unquoted string, as written.
    Raw(String),
}

/// `text` as SNBT; `None` when it is not.
pub fn parse(text: &str) -> Option<Snbt> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = Reader {
        chars: &chars,
        at: 0,
    };
    let v = p.value()?;
    p.space();
    (p.at == chars.len()).then_some(v)
}

impl Snbt {
    /// As a JSON value: compounds are objects, lists and typed arrays arrays, `true`/`false` booleans, a
    /// number's type suffix (`5b`, `1.5f`) is dropped and an int is read as an integer.
    pub fn to_json(&self) -> Value {
        match self {
            Snbt::Compound(entries) => Value::Object(
                entries
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_json()))
                    .collect::<Map<_, _>>(),
            ),
            Snbt::List(_, items) => Value::Array(items.iter().map(Snbt::to_json).collect()),
            Snbt::Str(s) => Value::String(s.clone()),
            Snbt::Raw(s) => scalar(s),
        }
    }

    /// As SNBT text, literals as they were read.
    pub fn to_text(&self) -> String {
        match self {
            Snbt::Compound(entries) => {
                let body: Vec<String> = entries
                    .iter()
                    .map(|(k, v)| format!("{}:{}", key(k), v.to_text()))
                    .collect();
                format!("{{{}}}", body.join(","))
            }
            Snbt::List(prefix, items) => {
                let body: Vec<String> = items.iter().map(Snbt::to_text).collect();
                let prefix = prefix.map(|p| format!("{p};")).unwrap_or_default();
                format!("[{prefix}{}]", body.join(","))
            }
            Snbt::Str(s) => quote(s),
            Snbt::Raw(s) => s.clone(),
        }
    }
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn key(k: &str) -> String {
    let bare = !k.is_empty()
        && k.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-.+".contains(c));
    if bare { k.to_owned() } else { quote(k) }
}

struct Reader<'a> {
    chars: &'a [char],
    at: usize,
}

impl Reader<'_> {
    fn space(&mut self) {
        while self.chars.get(self.at).is_some_and(|c| c.is_whitespace()) {
            self.at += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        self.space();
        let hit = self.chars.get(self.at) == Some(&c);
        self.at += usize::from(hit);
        hit
    }

    fn value(&mut self) -> Option<Snbt> {
        self.space();
        match self.chars.get(self.at)? {
            '{' => self.compound(),
            '[' => self.list(),
            '"' | '\'' => self.quoted().map(Snbt::Str),
            _ => self.bare().map(Snbt::Raw),
        }
    }

    fn compound(&mut self) -> Option<Snbt> {
        self.at += 1;
        let mut entries = Vec::new();
        if self.eat('}') {
            return Some(Snbt::Compound(entries));
        }
        loop {
            self.space();
            let key = match self.chars.get(self.at)? {
                '"' | '\'' => self.quoted()?,
                _ => self.bare()?,
            };
            if !self.eat(':') {
                return None;
            }
            entries.push((key, self.value()?));
            if self.eat('}') {
                return Some(Snbt::Compound(entries));
            }
            if !self.eat(',') {
                return None;
            }
        }
    }

    fn list(&mut self) -> Option<Snbt> {
        self.at += 1;
        let mut prefix = None;
        if let Some(p @ ('B' | 'I' | 'L')) = self.chars.get(self.at).copied()
            && self.chars.get(self.at + 1) == Some(&';')
        {
            prefix = Some(p);
            self.at += 2;
        }
        let mut items = Vec::new();
        if self.eat(']') {
            return Some(Snbt::List(prefix, items));
        }
        loop {
            items.push(self.value()?);
            if self.eat(']') {
                return Some(Snbt::List(prefix, items));
            }
            if !self.eat(',') {
                return None;
            }
        }
    }

    fn quoted(&mut self) -> Option<String> {
        let quote = self.chars[self.at];
        self.at += 1;
        let mut s = String::new();
        loop {
            let c = *self.chars.get(self.at)?;
            self.at += 1;
            match c {
                c if c == quote => return Some(s),
                '\\' => {
                    s.push(*self.chars.get(self.at)?);
                    self.at += 1;
                }
                c => s.push(c),
            }
        }
    }

    fn bare(&mut self) -> Option<String> {
        let start = self.at;
        while self
            .chars
            .get(self.at)
            .is_some_and(|c| c.is_alphanumeric() || "_-.+".contains(*c))
        {
            self.at += 1;
        }
        (self.at > start).then(|| self.chars[start..self.at].iter().collect())
    }
}

fn scalar(s: &str) -> Value {
    match s {
        "true" => return Value::Bool(true),
        "false" => return Value::Bool(false),
        _ => {}
    }
    let (digits, suffix) = match s.char_indices().last() {
        Some((i, c)) if "bBsSlLfFdD".contains(c) && i > 0 => {
            (&s[..i], Some(c.to_ascii_lowercase()))
        }
        _ => (s, None),
    };
    let float = matches!(suffix, Some('f' | 'd')) || digits.contains(['.', 'e', 'E']);
    if !float && let Ok(i) = digits.parse::<i64>() {
        return Value::from(i);
    }
    match digits.parse::<f64>().ok().and_then(Number::from_f64) {
        Some(n)
            if digits
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_digit() || "-+.".contains(c)) =>
        {
            Value::Number(n)
        }
        _ => Value::String(s.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_item_nbt() {
        let text = r#"{Enchantments:[{id:"minecraft:sharpness",lvl:5s}],Unbreakable:1b,display:{Name:'{"text":"A"}'},x:[B;1b,2b],f:1.5f,s:abc}"#;
        let v = parse(text).unwrap();
        assert_eq!(
            v.to_json(),
            json!({"Enchantments": [{"id": "minecraft:sharpness", "lvl": 5}], "Unbreakable": 1,
                "display": {"Name": "{\"text\":\"A\"}"}, "x": [1, 2], "f": 1.5, "s": "abc"})
        );
        // Literals and their types survive a round trip.
        assert_eq!(
            parse(&v.to_text()).unwrap(),
            parse(
                r#"{Enchantments:[{id:"minecraft:sharpness",lvl:5s}],Unbreakable:1b,display:{Name:"{\"text\":\"A\"}"},x:[B;1b,2b],f:1.5f,s:abc}"#
            )
            .unwrap()
        );
        assert_eq!(parse("{}").unwrap().to_json(), json!({}));
        assert_eq!(parse("{a:true}").unwrap().to_json(), json!({"a": true}));
        assert_eq!(parse("{a:"), None);
        assert_eq!(parse("{a:1} x"), None);
    }
}
