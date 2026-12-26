- Fixed: a pipeline version is found only under the number the list shows. `/versions/+1` and `/versions/01` used to open
  version 1; they now answer that there is no such version.
- Internal: more tests of pipelines, their checks and deploys, the setup of change data capture and access decisions.
