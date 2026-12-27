- Fixed: the Helm chart's default `platformd`, `operator` and `collector` images are the ones a release pushes: `ghcr.io/krishivai/...`
  (it named a registry path that does not exist) at the release's version. The registry and tag are set once, as
  `images.registry` and `images.tag`; `platformd.image`, `operator.image` and `operator.collectorImage` still replace one
  image.
