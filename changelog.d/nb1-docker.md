- Internal: the `docker` sandbox backend. Every sandbox is a container with a network of its own, a read-only root
  and no published port, and the platform reaches its agent over TLS with a certificate on both sides. It needs a
  rootful engine on Linux. Nothing starts it yet.
