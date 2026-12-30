- Fixed: a statement that the engine refuses before it runs, such as one with a syntax error or an unknown column, is one
  row of the query history. It was two on engines before 0.4.0, which record such a statement under an id of their own.
