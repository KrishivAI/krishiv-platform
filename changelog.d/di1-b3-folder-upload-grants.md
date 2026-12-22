- Added: a grant on a folder of a volume with `write` now lets its holder upload files under that folder (start,
  complete, abort and resume); a path the caller only reads answers 403, and one outside its folders 404.
- Added: a grant on a folder of a volume reaches the files under that folder only; its holder lists under the folder, and
  a list above it shows the granted folders alone.
