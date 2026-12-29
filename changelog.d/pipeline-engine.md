- Changed: on an installation with computes, the check and the deploy of a pipeline ask the engine of the pipeline's
  compute, as the caller. A deploy is still refused with `KRISHIV_PIPELINE_DEPLOY_UNAVAILABLE`, and the answer names what
  the engine does not say yet.
- Upgrade: the migration `20261228090200_pipeline_checks` adds a table; nothing to do.
