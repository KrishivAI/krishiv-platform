- Added: the console build writes `THIRD-PARTY-NOTICES.txt`: every npm package with code in the shipped files, its
  version, licence, licence text and NOTICE file, and the fonts the console ships with their licence (SIL OFL 1.1).
  platformd serves it at `/THIRD-PARTY-NOTICES.txt`; each release archive and the platformd image carry it, and
  `NOTICE` points to it. The build fails when a shipped package or font has no licence file.
