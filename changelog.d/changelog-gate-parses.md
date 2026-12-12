- Internal: the `changelog` gate parses every fragment a PR adds or changes, so an unknown kind fails on the PR,
  not at release-check; two fragments with the kinds `API` and `Console` now say `Added`.
