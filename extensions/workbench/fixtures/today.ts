export default {
  "generated_at": "2026-12-19T22:40:00Z",
  "items": [
    {
      "id": "pr:Solea-AI/solea#1256",
      "group": "waiting",
      "kind": "pull_request",
      "title": "Review: keep the route order when a visit is rescheduled",
      "source": "solea#1256",
      "url": "https://example.com/solea/pull/1256",
      "updated_at": "2026-12-19T20:15:00Z",
      "detail": "**Waiting for your review.** Checks are passing, 6 files changed.\n\nRescheduling a visit used to move it to the end of the route. This keeps its place unless the new time falls outside the route's window.\n\n### Worth a look\n\n- `reorder_stops` now returns early when the time is unchanged\n- The new test covers a visit moved to another day\n\n### Open question\n\n> Should a visit moved to another technician keep its position too?"
    },
    {
      "id": "proposal:bulk-reschedule",
      "group": "waiting",
      "kind": "proposal",
      "title": "Decide: bulk reschedule for weather days",
      "source": "Product pipeline",
      "url": "https://example.com/proposals/bulk-reschedule",
      "updated_at": "2026-12-18T16:30:00Z",
      "detail": "**Needs a decision** before work can start.\n\n### Pitch\n\nLet office staff pick a day and an area, then move every visit in it to the next open slot, with one message to each customer.\n\n### Options\n\n1. **Next open slot**: fastest to build, staff can't choose the day\n2. **Pick the target day**: one more step, and it can overfill that day\n\n### Blocking question\n\nDo customers confirm the new time, or only get told about it?"
    },
    {
      "id": "linear:SOL-5640",
      "group": "running",
      "kind": "linear",
      "title": "Fix the sort order on the route problems list",
      "source": "SOL-5640",
      "url": "https://example.com/issue/SOL-5640",
      "updated_at": "2026-12-19T22:05:00Z",
      "detail": "**In progress**, High priority.\n\nRoute problems are sorted by when they were found, so the most urgent ones end up at the bottom.\n\n### Plan\n\n- [x] Sort by severity, then by route start\n- [ ] Keep the order stable when the list refreshes\n- [ ] Add a test for an empty list"
    },
    {
      "id": "signal:sentry-route-timeout",
      "group": "new",
      "kind": "signal",
      "title": "TimeoutError in optimize_route",
      "source": "Sentry",
      "url": "https://example.com/issues/route-timeout",
      "updated_at": "2026-12-19T21:50:00Z",
      "detail": "**14 events in the last hour**, first seen today.\n\n```\nTimeoutError: optimize_route exceeded 30s\n  at solve (routing/solver.py:88)\n  at optimize_route (routing/tasks.py:41)\n```\n\nEvery event has more than 40 stops on the route."
    }
  ]
};
