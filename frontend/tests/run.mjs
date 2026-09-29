/* Imports every suite, so `node frontend/tests/run.mjs` is the single entry
   point the Rust test invokes. The order is fixed only so a failure is
   reproducible; the built-in runner runs them concurrently anyway. */

import './app.test.mjs';
import './catalog.test.mjs';
import './detail.test.mjs';
