- Fixed: a token with scope `read` or `run` can run and cancel statements, which it was refused before. Its statements
  only read, whatever its holder may write, and it cancels no open statement that may write.
