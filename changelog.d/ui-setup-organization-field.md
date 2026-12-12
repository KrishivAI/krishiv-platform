- Fixed: the console's setup page asks for the organization's name, which a setup link needs, and sends it; a
  field the server refuses (organization, name, email or password) now has its own sentence under it and takes
  focus, instead of one general "Check what you typed" under the form.
- Changed: the console's pages before sign-in speak plainly. The setup page no longer shows the server's host name
  or the build's version, and says when its link expires as a local time ("expires at 2:36 PM"; "expires soon"
  under five minutes) instead of counting minutes. The invitation names the day it expires. The sign-in,
  setup and invitation pages no longer use words such as "console", "sign-in methods" or "a link of kind"; their
  error boxes show the support id but not the error class or SQLSTATE. The error page no longer puts the release in
  its sentence: a released version shows as a quiet line under it, a development build not at all.
- Changed: a refusal that names no field of the form no longer says "Check what you typed": the setup page says
  its link did not work and to run "krishiv admin init" for a new one, sign-in asks for the email address and
  password, and an invitation says to ask the person who invited you for a new one. The setup button reads
  "Continue"; its second-step choice is a framed group set apart from the password help. A setup link that ends
  while its form is open keeps what was typed: the ended-link sentence goes above the form and the button is
  disabled.
- Changed: the setup form names every empty field under it with its own sentence (not only the browser's first),
  and mentions the 255-character limit only for a name that is too long. When the sign-in page cannot load the
  ways to sign in, it offers a Try again button and shows the support id with its copy button. Plainer sign-in copy:
  "two-step sign-in", "an admin of your organization", a wrong code's likely cause (codes change every 30
  seconds), and an unfinished second step said without blame or time pressure.
- Fixed: the setup and invitation forms catch a password over the server's 1,024-byte limit before the call ("Use a
  shorter password."), instead of the link's "did not work" sentence. A setup field the server refused stops
  showing its sentence once its value is changed. A setup link found gone when the page regains focus keeps the
  typed form, closed, like one that ends while the form is open.
