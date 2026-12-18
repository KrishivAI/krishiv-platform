- Security: a commit to an Iceberg table is refused (`400`) when the manifest lists and manifests it makes the
  catalog read are over 1 GiB in total. Each file was already held to 256 MiB, but not their sum.
