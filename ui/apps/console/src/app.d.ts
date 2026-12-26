// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
declare global {
  namespace App {
    interface PageState {
      /** This page opened the record in the address, so closing it goes back to the entry before. */
      recordOpened?: boolean;
    }
  }
}

export {};
