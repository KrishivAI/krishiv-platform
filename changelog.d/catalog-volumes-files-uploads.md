- Added: catalog volumes and their files: `/Volumes/` and `vol://` paths, write handles on a staging key with the
  commit's read, and uploads in parts (`files:upload`, pre-signed part URLs, `:complete` with a 5 GB limit, `:abort`,
  housekeeping's abort of uploads left past their day-long handle) on the folder store and on S3 (`sts` keys).
- Added: the id kinds `vol_` (volume) and `tbl_` (table).
- Fixed: the S3 `sts` key mode accepts every id prefix (`sp_`, `team_` were refused) and cuts the `AssumeRole`
  session name at 64 characters.
