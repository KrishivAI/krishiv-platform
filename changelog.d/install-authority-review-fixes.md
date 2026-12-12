- Fixed: the install authority refuses an issuer before its validity starts (`install_authority_not_yet_valid`) and
  issuers that do not chain to its root, refuses a key file that is not a regular owner-only file (a FIFO no longer
  blocks the start), and syncs its folder and the parent before any path returns the authority.
