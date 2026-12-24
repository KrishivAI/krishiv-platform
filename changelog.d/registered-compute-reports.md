- Added: a registered compute can report its own queries. A manager of the compute makes a report token on its Settings
  tab, and the engine sends its events to `POST /api/v1/w/{ws}/computes/{compute}/events:report`. The queries are listed
  beside the platform's own with the mark "reported by the compute", and only a manager of the compute sees their text.
- Added: the Queries list has the filter `reported_by`, and Usage names what registered computes reported on a line of
  its own. The platform did not check these figures: no total, cost or budget has them.
