- Added: the release builds the platformd image (x86_64 and aarch64, assembled by crane from the release binaries)
  and the compose form's images, signs them, and renders their digests into `compose.yml` and `install.sh`. The
  platformd image ships the TPC-H sample bundle (`/usr/share/krishiv/samples`, `KRISHIV_SAMPLES_DIR` in
  `compose.yml`); the binary archives do not carry it yet.
- Added: `install.sh` takes `KRISHIV_INSTALL_COMPOSE_FILE` (an absolute path) to install a compose file from disk,
  checked against the same SHA-256 manifest as a download.
- Changed: the release's security scans run on the rendered bundle (Trivy on the images by digest, a live scan of an
  install made by `install.sh`) and gate signing.
