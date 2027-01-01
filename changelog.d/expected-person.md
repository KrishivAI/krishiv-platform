- Added: a request that changes something with a session cookie may name the person it is made for, in the header
  `X-Krishiv-Expected-Person`. When somebody else is signed in, the server answers `403` with the class
  `KRISHIV_OTHER_PERSON` and changes nothing.
- Changed: the console sends this header with every change, and no longer asks who is signed in before each save, run
  or schedule. When somebody else signed in in another tab, the change is refused and the page starts afresh for them.
