- Added: files in volumes over the API (0.2): start, complete and abort an upload in parts, list, read (a pre-signed
  download URL) and delete a file, under `/api/v1/w/{ws}/volumes/{vol}/files`. `platformd` serves them from the
  install's object store (`KRISHIV_OBJECT_STORE_URL`). With only a storage folder, files are listed but an upload or a
  download is refused; with neither, the routes are absent. File and upload ids have the prefixes `fil_` and `fwh_`. A read right
  after an upload waits up to 2 seconds for the file to reach its path, so that its download URL keeps working.
- Added: `KRISHIV_OBJECT_STORE_PUBLIC_URL`, the object store's address as browsers and the CLI reach it. The
  upload and download URLs name it. Without it they name `KRISHIV_OBJECT_STORE_URL`, unless only the install's own
  network knows that name. An upload or a download is refused, and says that the public address is not set, when people
  could not reach the address; that includes a loopback address when the console is opened from other machines. The
  console's content security policy lets its pages connect to that address. An `https` object store needs a
  certificate from a public authority.
- Changed: the Docker Compose install publishes its object store on `127.0.0.1:8473`, for uploads to volumes and
  downloads from this machine's browsers, and `platformd` makes the store's bucket there
  (`KRISHIV_OBJECT_STORE_MAKE_BUCKET`, off elsewhere). The store answers the console's origin only. `install.sh` checks that the port
  is free.
- Added: a personal schema's storage limit (the workspace setting `schema.personal_quota_bytes`, 100 GB unless set)
  holds for the files in its volumes: an upload that does not fit is refused with `quota_exceeded`. Deleting a file
  makes room.
- Added: an upload to a volume that is not completed within 24 hours is aborted, and the object store drops its parts.
  Objects an ended upload left in a volume's `.staging/` folder are deleted a day later.
- Added: a broken upload to a volume can go on: `GET /api/v1/w/{ws}/volumes/{vol}/uploads/{handle}` names the parts the
  store holds and gives a new URL for each of the others. On AWS, the role the install assumes for uploads needs
  `s3:ListMultipartUploadParts`.
- Added: starting, completing, aborting, deleting, restoring, moving and downloading a file in a volume leave an audit
  record (`file.upload`, `file.commit`, `file.upload_abort`, `file.delete`, `file.restore`, `file.move`,
  `file.download`) that names the file (a moved folder: its new path) and its volume.
