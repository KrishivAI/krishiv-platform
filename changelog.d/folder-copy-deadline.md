- Fixed: a volume copy that was slower than its lease could still land after a newer save of the same file, for
  example when the file was saved with earlier bytes again. A folder store now refuses the copy once the lease has
  ended. An object store gets a 60-second limit on the request; see "Copies of volume files in an object store".
