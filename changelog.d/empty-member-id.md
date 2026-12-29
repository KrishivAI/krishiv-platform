- Fixed: a compute now starts when its engine reports member ids and the platform passed none (the compose
  default); every start was refused until it timed out. A member that answers ready and is refused on its
  identity now says so in the failure reason.
