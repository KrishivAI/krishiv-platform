- Changed: a pipeline may set only the engine settings that the guide lists. Any other `spark.`, `krishiv.`, `hive.` or
  `fs.` setting, in the project file or after `SET` in a SQL file, is refused with `KRISHIV_PIPELINE_CONF_NOT_SETTABLE`.
