- Added: Auto mode moves a compute's idle timeout: a quarter shorter after three idle stops that no one came back
  after, half longer (within the bounds) after one that someone did. Every change is listed at
  `GET /api/v1/w/{ws}/computes/{compute}/decisions` for 30 days. A value Auto chose above a lowered install maximum is
  cut to it within a minute.
- Changed: a compute change that names `idle_timeout`, `auto`, `mode` or `pinned` starts Auto's evidence again, and
  keeps the bounds and values a later release stored.
