- Internal: `krishiv-operator stage`, an init container that copies a member's trust and token Secrets into memory
  volumes at mode `0400`, so the engine accepts them; a rotated trust Secret reaches a member only in a new Pod. A
  sidecar copies the member token again whenever it is rewritten.
