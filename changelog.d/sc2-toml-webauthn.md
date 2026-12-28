- Changed: a new passkey registration now asks for an ES384 or RS256 key before an ES256 one (webauthn-rs 0.6.3), so some
  authenticators, such as Windows Hello, will register RS256; passkeys already registered keep working.
