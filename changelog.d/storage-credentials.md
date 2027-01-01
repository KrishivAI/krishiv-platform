- Added: storage credentials and external locations. `/api/v1/w/{ws}/storage-credentials` holds the AWS roles that
  reach files outside the platform, and `/api/v1/w/{ws}/external-locations` the `s3://` folders that each role is for.
  Two locations of a workspace never overlap, and none may touch the bucket of the managed files. Only who holds
  `MANAGE` on a credential sees its role. Grants on both work with the grants routes, and both are listed and handed
  over with the other objects a person owns. Nothing assumes the role or reads the bucket yet, so a wrong role or
  folder is not noticed when it is saved.
- Upgrade: one migration adds the tables `storage_credentials` and `external_locations`.
