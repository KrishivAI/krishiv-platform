- Fixed: on a `file://` root, two copies over one volume file running together, or a write by a compute while a
  copy ran, could lose the file's newest bytes. Copies over a file in one folder now run one at a time.
- Fixed: on a `file://` root, a file that cannot be removed or put back safely is now kept in its folder under a
  `.krishiv-conflict-` name, with a warning in the log, instead of a temporary name that housekeeping removes. It is
  listed after ten minutes.
