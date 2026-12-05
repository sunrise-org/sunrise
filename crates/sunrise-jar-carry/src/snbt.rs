//! A reader for the SNBT text 1.20 recipes and loot functions carry item NBT in, as JSON values.
use serde_json::{Map, Number, Value};

/// `text` as a JSON value: compounds are objects, lists and typed arrays are arrays, `true`/`false` are
/// booleans, a number's type suffix (`5b`, `1.5f`) is dropped and an int is read as an integer.
/// `None` when `text` is not SNBT.
pub fn parse(text: &str) -> Option<Value> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = Reader {
        chars: &chars,
        at: 0,
    };
    let v = p.value()?;
    p.space();
    (p.at == chars.len()).then_some(v)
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

    fn value(&mut self) -> Option<Value> {
        self.space();
        match self.chars.get(self.at)? {
            '{' => self.compound(),
            '[' => self.list(),
            '"' | '\'' => self.quoted().map(Value::String),
            _ => Some(scalar(&self.bare()?)),
        }
    }

    fn compound(&mut self) -> Option<Value> {
        self.at += 1;
        let mut o = Map::new();
        if self.eat('}') {
            return Some(Value::Object(o));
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
            o.insert(key, self.value()?);
            if self.eat('}') {
                return Some(Value::Object(o));
            }
            if !self.eat(',') {
                return None;
            }
        }
    }

    fn list(&mut self) -> Option<Value> {
        self.at += 1;
        // A typed array: `[B; 1, 2]`.
        if matches!(self.chars.get(self.at), Some('B' | 'I' | 'L'))
            && self.chars.get(self.at + 1) == Some(&';')
        {
            self.at += 2;
        }
        let mut items = Vec::new();
        if self.eat(']') {
            return Some(Value::Array(items));
        }
        loop {
            items.push(self.value()?);
            if self.eat(']') {
                return Some(Value::Array(items));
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
        assert_eq!(
            parse(
                r#"{Enchantments:[{id:"minecraft:sharpness",lvl:5s}],Unbreakable:1b,display:{Name:'{"text":"A"}'},x:[B;1b,2b],f:1.5f,s:abc}"#
            ),
            Some(
                json!({"Enchantments": [{"id": "minecraft:sharpness", "lvl": 5}], "Unbreakable": 1,
                "display": {"Name": "{\"text\":\"A\"}"}, "x": [1, 2], "f": 1.5, "s": "abc"})
            )
        );
        assert_eq!(parse("{}"), Some(json!({})));
        assert_eq!(parse("{a:true}"), Some(json!({"a": true})));
        assert_eq!(parse("{a:"), None);
        assert_eq!(parse("{a:1} x"), None);
    }
}
