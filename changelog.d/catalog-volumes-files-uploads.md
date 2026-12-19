- Added: catalog volumes and their files: `/Volumes/` and `vol://` paths, write handles on a staging key with the
  commit's read, and uploads in parts (`files:upload`, pre-signed part URLs, `:complete` with a 5 GB limit, `:abort`,
  housekeeping's abort of uploads left past their day-long handle) on the folder store and on S3 (`sts` keys).
- Added: the id kinds `vol_` (volume) and `tbl_` (table).
- Fixed: the S3 `sts` key mode accepts every id prefix (`sp_`, `team_` were refused) and cuts the `AssumeRole`
  session name at 64 characters.
- Added: `GET .../files/{path}/versions`, the versions of a file whose bytes are still held, or with `deleted=true` the files
  deleted at the path.
- Added: `POST .../files/{path}:restore`: an earlier version of a file becomes its current one again, or with `file_id` a
  deleted file comes back at its path.
