//! Auth (vault/CONTRACT.md §10): with `verify_jwt: true`, the host checks
//! `Authorization: Bearer <jwt>` as HS256 with jsonwebtoken and the
//! reserved project secret `CHISPA_JWT_SECRET`, `exp` required and checked
//! without leeway. A valid token reaches the function as `x-chispa-claims`
//! (the JSON of its claims); an invalid, missing or expired one, or a
//! project without the secret, is answered 401 `invalid_jwt` without
//! running the function.

use jsonwebtoken::Algorithm;
use jsonwebtoken::DecodingKey;
use jsonwebtoken::Validation;
use serde_json::Map;
use serde_json::Value;

/// Project secret with the HS256 key.
pub const JWT_SECRET: &str = "CHISPA_JWT_SECRET";

/// Header with the claims of a verified token; only the host sets it.
pub const CLAIMS_HEADER: &str = "x-chispa-claims";

/// The claims, as JSON, of the token in the `authorization` header value,
/// if it is valid for `secret`.
pub fn verify(authorization: Option<&str>, secret: Option<&str>) -> Option<String> {
    let (scheme, token) = authorization?.trim().split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let key = DecodingKey::from_secret(secret?.as_bytes()).ok()?;
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = 0;
    // `aud` is not configured per project, so it is not checked.
    validation.validate_aud = false;
    let data = jsonwebtoken::decode::<Map<String, Value>>(token.trim(), &key, &validation).ok()?;
    Some(Value::Object(data.claims).to_string())
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::EncodingKey;
    use jsonwebtoken::Header;
    use serde_json::json;

    use super::*;

    fn token(secret: &str, exp: u64) -> String {
        let claims = json!({ "sub": "user-1", "role": "authenticated", "exp": exp });
        let key = EncodingKey::from_secret(secret.as_bytes()).unwrap();
        jsonwebtoken::encode(&Header::new(Algorithm::HS256), &claims, &key).unwrap()
    }

    #[test]
    fn verifies_signature_and_expiry() {
        let now = jsonwebtoken::get_current_timestamp();
        let valid = format!("Bearer {}", token("s3cret", now + 600));
        let claims: Value =
            serde_json::from_str(&verify(Some(&valid), Some("s3cret")).unwrap()).unwrap();
        assert_eq!(claims["sub"], "user-1");
        assert_eq!(claims["role"], "authenticated");

        let forged = format!("Bearer {}", token("other", now + 600));
        assert_eq!(verify(Some(&forged), Some("s3cret")), None);
        let expired = format!("Bearer {}", token("s3cret", now - 5));
        assert_eq!(verify(Some(&expired), Some("s3cret")), None);
        assert_eq!(verify(None, Some("s3cret")), None);
        assert_eq!(verify(Some(&valid), None), None);
    }
}
