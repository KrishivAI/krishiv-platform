- Fixed: after the server's clock had been ahead (by a year, say) and was put right, the periodic clean-up work, such as
  the removal of expired links and old records, waited until the wrong date. It now runs again at once.
