//! Serde helpers for HTML `application/x-www-form-urlencoded` and query-string deserialization.
//!
//! Real browsers submit empty `<input type="number">` fields as `field=` (an empty string) rather
//! than omitting the key. Stock `serde_urlencoded` fails with HTTP 422 when deserializing `""` into
//! `Option<i64>` / `Option<i32>` / `Option<i16>`. `empty_string_as_none` treats missing, `null`,
//! or whitespace-only values as `None` while still parsing valid numbers (from strings or native
//! integers).

use std::fmt;
use std::marker::PhantomData;
use std::str::FromStr;

use serde::de::{self, Deserializer, Visitor};

/// Deserializes an optional `FromStr` value where missing, `null`, or blank strings become `None`.
pub fn empty_string_as_none<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: FromStr,
    T::Err: fmt::Display,
{
    struct EmptyAsNoneVisitor<T>(PhantomData<T>);

    impl<'de, T> Visitor<'de> for EmptyAsNoneVisitor<T>
    where
        T: FromStr,
        T::Err: fmt::Display,
    {
        type Value = Option<T>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an optional value or empty string")
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                trimmed.parse::<T>().map(Some).map_err(E::custom)
            }
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            v.to_string().parse::<T>().map(Some).map_err(E::custom)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            v.to_string().parse::<T>().map(Some).map_err(E::custom)
        }
    }

    deserializer.deserialize_option(EmptyAsNoneVisitor(PhantomData))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::{Form, FromRequest};
    use axum::http::{Request, header};
    use serde::Deserialize;

    use super::empty_string_as_none;

    #[derive(Debug, Deserialize, PartialEq)]
    struct SampleForm {
        title: String,
        #[serde(default, deserialize_with = "empty_string_as_none")]
        poll_max_votes: Option<i16>,
        #[serde(default, deserialize_with = "empty_string_as_none")]
        poll_expires_days: Option<i64>,
    }

    async fn extract_form(
        body: &'static str,
    ) -> Result<SampleForm, axum::extract::rejection::FormRejection> {
        let req = Request::builder()
            .method("POST")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .expect("req");
        Form::<SampleForm>::from_request(req, &())
            .await
            .map(|Form(v)| v)
    }

    #[tokio::test]
    async fn blank_urlencoded_numbers_deserialize_as_none() {
        let parsed = extract_form("title=Hello&poll_max_votes=1&poll_expires_days=")
            .await
            .expect("empty optional numeric field must not 422");
        assert_eq!(
            parsed,
            SampleForm {
                title: "Hello".to_string(),
                poll_max_votes: Some(1),
                poll_expires_days: None,
            }
        );

        let omitted = extract_form("title=Hello")
            .await
            .expect("omitted optional fields");
        assert_eq!(omitted.poll_max_votes, None);
        assert_eq!(omitted.poll_expires_days, None);

        let bad = extract_form("title=Hello&poll_expires_days=abc").await;
        assert!(bad.is_err(), "non-numeric non-empty values must still fail");
    }
}
