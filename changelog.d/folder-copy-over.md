- Fixed: on a `file://` root, two copies over one volume file running together, or a write by a compute while a
  copy ran, could lose the file's newest bytes. Copies over a file in one folder now run one at a time.
