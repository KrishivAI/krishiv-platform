- Changed: teams and service principals follow the naming rules workspaces have: 1 to 63 ASCII letters, digits, `-`
  and `_`, beginning with a letter, never the form of an id, and not `system`, `admin`, `users`, `default` or
  `krishiv` (`400`, for a reserved name with the class `KRISHIV_NAME_RESERVED`). Before, a name could be any text of
  up to 255 characters. The names of access tokens stay free text. A compute's name begins with a letter and is
  not one of the reserved names.
- Changed: a service principal's name is unique in its organization, in any letter case. A second one is refused with
  `409` and the class `KRISHIV_SERVICE_PRINCIPAL_NAME_TAKEN`.
- Added: a renamed workspace's old name is held for it for 90 days. No other workspace of the organization can take
  it; the workspace itself can take it back.
- Added: `platformd serve` does not start when the stored name keys were made by another version of the name folding.
- Upgrade: migration `20261218135000_identity_service_principal_name` adds a unique index on service principal names
  and fails while two service principals of one organization have the same name, in any letter case: rename or delete
  one of them before upgrading. After such a failure, rename or delete one, run
  `DROP INDEX CONCURRENTLY principals_service_name` and migrate again. Other stored names keep working; a script that makes teams or service
  principals with spaces or other characters in their names must change them.
