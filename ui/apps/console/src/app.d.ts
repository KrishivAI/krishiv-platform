// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
declare global {
  namespace App {
    interface PageState {
      /** This page opened the record in the address, so closing it goes back to the entry before. */
      recordOpened?: boolean;
      /** On a phone: a step of the job editor is open, as a page of its own. */
      jobStep?: boolean;
    }
  }
}

export {};
