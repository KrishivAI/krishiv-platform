- Internal: the computes pass test whose lease is taken over during a backend call waits for the pass to be
  inside the call before moving the clock (a timing flake on a loaded runner).
