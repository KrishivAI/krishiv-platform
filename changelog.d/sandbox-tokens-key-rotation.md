- Added: `platformd` replaces the key that signs its tokens every 90 days. The next key is in `GET /api/v1/auth/keys` an
  hour before it signs, and the old one stays there 30 minutes after, so a service of your own that reads the set again
  when it meets an unknown `kid` refuses no token.
- Internal: the platform's signer can make the tokens of a notebook's or a job's sandbox, and of a Git operation's.
  Nothing asks for them yet.
- Upgrade: `platform-signer.json` has a new version, written when the file is made or a key is replaced. This release
  reads the old one; an older `platformd` does not start with the new one.
