//! JSON that comes from a phone.

use serde::de::{DeserializeSeed, Deserializer, Error, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};
use std::cell::Cell;
use std::fmt;

pub type Frame = Map<String, Value>;

/// The app needs a few dozen. Without a limit, 24 MB of `[0,0,0,…` would take
/// up hundreds of megabytes here.
const MOST_VALUES: usize = 10_000;
/// What a small object takes up here, although it is only a few letters long.
const EACH: usize = 700;

/// The value, and about how much memory it takes up.
///
/// What was checked is also what is passed on: a name that comes twice counts
/// once, and it is the last one, as in the engine.
pub fn read(text: &[u8]) -> serde_json::Result<(Value, usize)> {
    let left = Cell::new(MOST_VALUES);
    let mut reader = serde_json::Deserializer::from_slice(text);
    let value = Limited(&left).deserialize(&mut reader)?;
    reader.end()?;
    Ok((value, text.len() + (MOST_VALUES - left.get()) * EACH))
}

struct Limited<'a>(&'a Cell<usize>);

impl<'de> DeserializeSeed<'de> for Limited<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Value, D::Error> {
        let left = self.0.get();
        self.0.set(
            left.checked_sub(1)
                .ok_or_else(|| D::Error::custom("too many values"))?,
        );
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Limited<'_> {
    type Value = Value;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("JSON")
    }

    fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
        Ok(Value::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
        Ok(Value::Number(value.into()))
    }

    fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
        Ok(Number::from_f64(value).map_or(Value::Null, Value::Number))
    }

    fn visit_str<E>(self, value: &str) -> Result<Value, E> {
        Ok(Value::String(value.to_owned()))
    }

    fn visit_string<E>(self, value: String) -> Result<Value, E> {
        Ok(Value::String(value))
    }

    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut from: A) -> Result<Value, A::Error> {
        let mut list = Vec::new();
        while let Some(value) = from.next_element_seed(Limited(self.0))? {
            list.push(value);
        }
        Ok(Value::Array(list))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Value, A::Error> {
        let mut map = Map::new();
        while let Some(name) = from.next_key::<String>()? {
            map.insert(name, from.next_value_seed(Limited(self.0))?);
        }
        Ok(Value::Object(map))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_like_everybody_else() {
        for text in [
            "null",
            "true",
            "-7",
            "18446744073709551615",
            "2.5e3",
            r#""សួស្តី \u0000 \ud83d\udc4d""#,
            r#"[1,[2,{"a":[]}],{}]"#,
            r#"{"t":"ask","line":"x","frame":{"id":1798357300001,"req":"ping"}}"#,
            r#"{"a":1,"b":2,"a":3}"#,
        ] {
            let theirs: Value = serde_json::from_str(text).unwrap();
            assert_eq!(read(text.as_bytes()).unwrap().0, theirs, "{text}");
        }
        for text in ["", "{", "1 2", "[1,]", "nul", "{\"a\"}", "\"\u{1}\"", "NaN"] {
            assert!(read(text.as_bytes()).is_err(), "{text}");
        }
        assert!(read(&[b'"', 0xff, b'"']).is_err());
    }

    #[test]
    fn what_is_short_to_write_counts_for_what_it_takes_up() {
        let size = |text: &str| read(text.as_bytes()).unwrap().1;
        let many = format!("[{}1]", r#"{"a":1},"#.repeat(1_000));
        assert!(size(&many) > 2_000 * size_of::<serde_json::Map<String, Value>>());
        assert!(size(&many) > 1_000_000);
        let long = format!("\"{}\"", "x".repeat(5_000_000));
        assert!((5_000_000..5_010_000).contains(&size(&long)));
    }

    #[test]
    fn neither_width_nor_depth_can_fill_the_memory() {
        assert!(read(format!("[{}0]", "0,".repeat(9_000)).as_bytes()).is_ok());
        assert!(read(format!("[{}0]", "0,".repeat(20_000)).as_bytes()).is_err());
        assert!(read(&b"[".repeat(1_000_000)).is_err());
        assert!(read(&b"{\"a\":".repeat(200_000)).is_err());
        let long = format!("\"{}\"", "x".repeat(5_000_000));
        assert!(read(long.as_bytes()).is_ok());
    }
}
