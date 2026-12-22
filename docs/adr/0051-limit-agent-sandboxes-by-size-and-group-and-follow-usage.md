---
status: accepted
date: 2026-12-22
---

# Limit agent sandboxes by size and group, and follow the usage that is left

This adds to the agent class's limits of ADR 0041 and to the start checks of ADR
0043. Both stand.

## Context and problem statement

`pool.agent.max_running` counts sandboxes. That worked while they were all
`large`. browser-lane (ADR 0049) runs on `default`, which costs half as much an
hour, so the same money runs twice as many. One number cannot allow that and
also hold back 24 `large` ones. It also lets one sharded test run hold every
sandbox the class may run.

More sandboxes need more starts, which are the scarcer thing: each costs one,
whatever its size, and boat's hourly window is the first to fill. The pool reads
`boat limits` before each start, but it only refuses at a cutoff: the class's
daily reserve, or no start left this hour. Up to that point it runs at full
width, and then it stops. It never runs more either, and the plan's included
hours are lost at the end of its month: on 22 December one plan had 73% of them
left for 44% of the month.

How does the pool run more small sandboxes without spending the hour's starts or
other agents' share, and use the hours that are paid for?

## Decision drivers

- What a limit counts matches what boat charges for.
- One caller cannot take every sandbox, or every start.
- The pool slows down before boat refuses, speeds up when hours would be left
  over, and does both without anyone editing the config.
- `pool.json` stays readable to an earlier drawbar.

## Considered options

1. Limits by size and by group, which shrink and grow with the starts and hours
   that are left.
2. A pool class of its own for browser runs, which ADR 0049 left open.
3. A higher `max_running` and nothing else.

## Decision outcome

Chosen: option 1.

- **Size.** `pool.agent.max_running_size` limits what the running sandboxes add
  up to, in boat's `default` size: `small` 0.5, `default` 1, `large` 2, and 6
  for `xlarge` or a type drawbar does not know. It works next to `max_running`
  and is unset by default. A sandbox bigger than the whole limit is refused with
  exit 77, since it would wait forever. The pool stops idle sandboxes to make
  room only when that makes enough.
- **Group.** `drawbar pool acquire agent --group NAME` counts the sandbox
  against `[pool.agent.groups.NAME]` while it is held: `max_held`, and a
  `start_reserve` and `hour_reserve` that apply when they are higher than the
  class's. Idle sandboxes do not count, since any acquire can stop them.
  browser-lane uses the group `browser`. Its limits come from the config, never
  from the caller.
- **The hour.** `hour_reserve` leaves some of the hour's starts to cargo-lane.
- **Easing.** Below `pool.agent.ease_below` percent (50) of the day's or the
  hour's starts, `max_running`, `max_running_size` and `max_held` shrink in a
  straight line, down to nothing at the reserve. They also shrink when a smaller
  part of the plan's hours is left than of its month. The lowest applies, and
  one sandbox may always run. The check uses the `boat limits` answer the pool
  already reads before each start, so it needs no timer and no extra call, and
  the limits grow back as boat's windows free starts.
- **Growth.** While a larger part of the plan's hours is left than of its month,
  the same limits, `max_members` and the time an idle agent sandbox stays up grow
  by that ratio, up to `pool.agent.max_growth` times (1, so off, by default). They
  grow only while at least half of the day's and the hour's starts is left, since
  more sandboxes need more starts. A longer idle time spends hours to save starts.
  An acquire plans before it reads `boat limits`, so the reaper, which runs every
  minute, records the growth in `pool.json`, and so does each start. A record
  older than 5 minutes does not count.
- **What easing leaves alone.** Handing out a running sandbox spends no start,
  so it is never eased, and no running sandbox is stopped early.

### Consequences

- Good: 24 `large` or 48 `default` cost the same an hour, and one setting allows
  both.
- Good: a busy hour gets slower before it fails.
- Bad: easing is on by default, so a class that never came near its limits before
  may now wait when less than half of a window is left.
- Bad: growth raises a ceiling. It uses more hours only when agents wait for a
  sandbox or come back to a warm one.
- Bad: a large request can wait while smaller ones keep taking the room. The pool
  has no queue order, as before.
- Bad: an earlier drawbar that writes `pool.json` drops the group of a held
  sandbox, so it stops counting against its group until the next acquire.

## Pros and cons of the other options

### A pool class of its own

- Good: separate members, so a browser run never stops another agent's idle
  sandbox.
- Bad: an earlier drawbar cannot read a class it does not know, and refuses the
  whole `pool.json`.
- Bad: each further kind of load needs another class in the code. A group is a
  name in the config.

### A higher max_running and nothing else

- Good: no code.
- Bad: it also allows 48 `large`, twice the cost, and a burst of 48 starts takes a
  fifth of an hour's starts.
