- Added: computes read and write managed tables in an object store (`KRISHIV_STORAGE_ROOT=s3://...`) with short-lived keys,
  one per table and person. This needs engine 0.4.0 or later and `KRISHIV_OBJECT_STORE_KEY_MODE=sts`; otherwise the
  compute's page and the log say why its statements do not see the tables.
- Added: `KRISHIV_STORAGE_LOCAL_FOLDER` names a folder for the state of pipelines and the files of table loads when the
  managed tables are in an object store.
- Changed: `platformd` does not start with `KRISHIV_STORAGE_ROOT` in an object store while managed tables are in a folder.
- Upgrade: if you moved `KRISHIV_STORAGE_ROOT` from a folder to an object store, set it back to the folder: tables made
  before the move cannot be read in the object store.
