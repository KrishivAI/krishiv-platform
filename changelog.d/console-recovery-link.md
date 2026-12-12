- Fixed: the console opens the link `krishiv admin init --recover` prints: the setup form without the organization's
  name adds one more organization admin, with a new passkey. On a one-person install it is the way back in after a
  lost passkey.
- Changed: setup and sign-in offer only a passkey as the second step, and no longer show or promise recovery codes,
  since this release does not take one-time or recovery codes. They say in one line how to get back in instead: run
  `krishiv admin init --recover` on the machine.
