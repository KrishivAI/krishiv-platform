- Fixed: the Helm chart's default `platformd` image is the one a release pushes, `ghcr.io/krishivai/platformd` (it named
  a registry path that does not exist) at the release's version. `images.registry` and `images.tag` set the registry and
  the tag; `platformd.image` still replaces the whole name.
