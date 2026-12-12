- Internal: the docker backend's engine tests build their test image once per nextest run instead of once per test,
  and each test ends itself at 50 seconds (under nextest's 60), its waits (the image lock, the `docker` commands)
  awaited so the limit reaches them; a slow test says where it was and still removes its containers (nightly
  2026-12-06 on vps2: six serial image builds took all six past 60 seconds).
