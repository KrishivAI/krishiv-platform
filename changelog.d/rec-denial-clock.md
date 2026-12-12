- Changed: `count_denial` takes the denial's minute from the caller (`platformd`'s clock), as `add_refusal_count`
  does, and refuses a minute that does not start a minute; both counting paths of an organization read one clock,
  and the denial tests pin their minute instead of freezing the database's.
