- Changed: a refused grant, role binding or organization grant write (and a refused `access:explain`) is counted
  before its denied audit record is written: at most 10 records a minute for one principal, action, object and
  reason, and 100 a minute for one principal; the rest are counted and summed into one summary record.
