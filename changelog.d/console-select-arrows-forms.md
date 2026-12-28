- Fixed: the list that filters an object's grants by person, and the list that chooses where a job runs, show their
  arrow in the console.
- Fixed: a stopped compute's Sessions and Workload say it is stopped, also when its engine is too old for the view;
  messages in these cards, the Events card and a notebook's versions keep the card's padding. A compute's Overview
  leaves the Sessions card out when its engine does not serve the view.
- Fixed: number column headers use the text font, and the query page's Connected list keeps the card's padding.
- Changed: a query without a title or a comment is headed by its first words instead of its id.
- Fixed: the SQL editor offers no Schedule for a file whose text the server does not store, since the new job would
  start without the text.
