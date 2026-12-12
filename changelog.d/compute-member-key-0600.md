- Fixed: under `compute.local_users` a member's private key is its own file, mode `0600`, in the member's directory
  (`<member dir>/key.pem`), written as the member's user by the new `krishiv-launch key` call (the key on stdin), and
  `krishiv.server.tls.keyFile` points there; before, the key was `0644` in the identity directory, which the engine
  refuses for a key (HQ1-2).
  A member made before this keeps no `0644` key: the next trust write removes it.
