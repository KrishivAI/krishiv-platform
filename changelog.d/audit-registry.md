- Added: `GET /api/v1/audit/actions` lists every action of the platform's routes and background tasks, not only the
  cancels.
- Added: Making, renaming, deleting, restoring and retrying a workspace, renaming the organization and changing a
  workspace setting each write an audit record.
- Added: Creating, changing and deleting a compute each write an audit record, and a change's record names the fields
  that changed. Starting, stopping and restarting one write a record when the request is accepted and one when its
  operation ends, with how it ended; both hold the operation's id.
- Added: Cancelling an operation or a statement, and installing the sample data, each write an audit record. The end
  of a sample install, of a workspace's creation and of a cancelled operation writes one too, with how it ended.
- Added: A refused request (`403`) to any recorded route writes an audit record with the reason, before the answer is
  sent. If the record cannot be written, the answer is `503`. Many equal refusals in a minute are counted in one
  record. The record names a compute that the caller may see by its id and its name, however the request spelled it,
  and never holds a part of the path that is no id. A request refused before its object is looked up (for example, by
  the limits of its token) and that gives a name is recorded under what the object is in, mostly the workspace.
- Added: A refused request that is answered `404`, because the caller may not know that the object is there, writes the
  same audit record, so an admin sees the attempt. The caller cannot tell it from an object that is not there. An id
  that names nothing leaves no record; a recorded request about access or a compute that gives a name leaves one in both
  cases, with the kind of object and no id.
- Added: A change of a workspace, its settings, the organization or a compute that is allowed but then fails (for
  example, the name is taken or `If-Match` is out of date) writes one `failed` audit record with the reason. So do a
  failed sample install request and a failed cancel of an operation or a statement, also of an expired one.
- Fixed: A statement's cancel writes its audit record also when the client goes away before the answer.
- Changed: The audit record of a refused statement also holds the token, the client, its address and its user agent.
- Added: A change of a person's own profile, tokens, sessions, recovery codes or passkeys, and of an organization's
  sign-in provider, that is allowed but then fails writes one `failed` audit record with the reason. A change made by
  an agent is recorded as one made by an agent, not by a service principal.
- Changed: A change of a grant or a role, in a workspace or the organization, that is allowed but then fails (for
  example, it would leave the organization without an admin) writes one `failed` audit record with the reason. The
  audit records of grants and roles now also hold the token, the client, its address and its user agent, like the
  other records.
- Fixed: The audit record of a grant names the object by the id the API uses (`ws_…`), the same for a grant that was
  made, refused or failed. Before, a grant that was made was recorded under an internal id, so a search by object
  missed it.
