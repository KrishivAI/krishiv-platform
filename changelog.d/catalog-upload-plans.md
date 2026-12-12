- Changed: an upload in parts names the file's size and each part's size and SHA-256 when it starts (at most 5 GB
  and 1,000 parts, every part but the last at least 5 MiB, refused with `400` otherwise); a part's URL is made only
  for a declared part and signs its size and checksum, so an upload parks at most its declared size in staging.
