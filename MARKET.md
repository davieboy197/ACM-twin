# Is this worth doing? What the market is actually doing

Written 30 November 2026, from web research done that day.
Forecasts are other people's estimates, not facts. Treat them
as direction, not promises.

## Short answer

Yes, the market is moving this way — toward AI running on
your own devices instead of in the cloud. This repo used to
sit on the edge of that market: a mesh protocol for
researchers. It now leads with the middle: a personal AI
that knows you, remembers you, and runs on your own devices,
privately. That is what Apple, Google and Microsoft are
selling to normal people, and it is the biggest part of the
on-device AI market.

The mesh is still here — it is the engine underneath, not
the product on the front. The Twin is how the AI knows it
is you, the memory is how it remembers you, and the routing
is how private work stays private. Nobody in the middle of
the market is selling the whole of that as open code, and
nobody is doing the departing half (WillCraft) at all.

## On-device AI is growing fast

- The global on-device AI market was valued at about
  **USD 13.6 billion in 2026** and is forecast to reach
  **USD 75.5 billion by 2033**, a compound annual growth rate
  of about **27.8%**. (Grand View Research)
- Over **54% of smartphones shipped globally in Q1 2026**
  were classified as GenAI-capable, up from just 11% in 2023.
  IDC projects that figure will hit 70% by year-end.
  (Counterpoint Research, via industry reporting)
- The push comes from two directions: cloud inference costs
  keep climbing as usage scales, and phone/PC chips now carry
  enough dedicated AI hardware (NPUs at 40–80 TOPS) to run
  useful small models locally.

## The standard is becoming hybrid, not all-local

Apple, Google and Microsoft are all doing the same thing:

- Apple rebuilt its on-device Foundation Models framework;
  small models run on the device, bigger ones only in
  Private Cloud Compute when needed.
- Google's Gemini Nano is landing in flagship phones, with
  the ML Kit GenAI Prompt API moving into production.
- Microsoft has Foundry Local and Windows AI APIs for
  local runtimes on CPUs, GPUs and NPUs.

The practical standard is: check locally first, process on
the device, use the cloud only when needed. The cloud is not
disappearing — training, advanced reasoning and heavy image
or video work still live there.

## Digital twins are growing too — mostly industrial

- The digital twin market was worth about **USD 32 billion
  in 2025**, forecast to about **USD 41.6 billion in 2026**
  and **USD 323 billion by 2035** (about 25.6% a year).
  (Global Market Insights)
- AI-powered digital twin forecasts are similar: about
  USD 31.5 billion in 2025, projected to USD 225 billion
  by 2032. (MarketsandMarkets)
- The money is in manufacturing, energy, automotive,
  healthcare and smart cities — factories and machines,
  not a personal twin for one person's devices.

## Where this project actually sits

| Part of the market | Who owns it | This project |
|---|---|---|
| On-device AI on phones/PCs | Apple, Google, Qualcomm, Microsoft | Uses it (Ollama gate), does not compete with it |
| Industrial digital twins | Siemens, NVIDIA, Tata, Wipro, and others | Not this — different market |
| Personal twin / mesh across your own devices | Nobody owns this yet | **This is the gap** |

What nobody has built yet is the bit this repo builds: a
personal identity that moves between your own devices, with
pairing, trust and private routing, as open code anyone can
take apart.

### Closest neighbour — Linger (December 2026)

- **Linger** (github.com/simplexai-labs/linger, created 10 November 2026,
  6,340 stars at 7 December 2026) is the first fast-growing open-source project
  in this project's own space: a personal AI agent that runs fully on your own
  PC, with local models and persistent memory.
- It does not do the Twin/mesh half: it is single-PC only, with no cross-device
  identity, pairing or routing between your own devices. So the gap in the table
  above still stands — it is narrower now, because the "personal AI with memory,
  locally" half has a real open-source entrant.
- Caveats: GitHub lists its licence as "NOASSERTION" (unclear), and its
  benchmark claims are self-reported.

### Closest in spirit — zeroclaw (December 2026)

- **zeroclaw** (github.com/zeroclaw-labs/zeroclaw, created 13 February 2026,
  33,706 stars at 7 December 2026, Apache-2.0, Rust) is the closest project
  in spirit to this one: "you own the agent, the data, the machine" — a
  fast, small, fully autonomous personal assistant that runs on any OS.
  It was still actively developed on 7 December 2026 (commits 6 December).
- It is single-machine, like Linger: no cross-device identity, no mesh,
  no pairing or routing between your own devices. It is the clearest
  proof the Twin-plus-mesh gap is still open — the ownership idea has
  real traction, and nobody has yet built the portable identity on top
  of it. Watch it; it is the neighbour most likely to close the gap
  from the other direction.

## Honest limits

- There is no proven demand for a personal mesh. No paying
  users, no proven product-market fit.
- The giants will eat the obvious parts. A one-person Rust
  project cannot compete with Apple or Google head-on, and
  should not try.
- Nothing in this repo is proven on real devices yet.
  Pairing, mDNS and the Ollama gate are tested in a sandbox,
  not on two phones or laptops on a real network.
- Forecasts disagree with each other by billions of dollars
  depending on who you ask. They agree on direction, not
  on size.

## The test that decides it

Whether this project becomes a good project is not decided
by these forecasts. It is decided by Phase 1: two real
devices pairing and running a real task. If that works,
there is a working demo of something the big companies
talk about but do not sell as a personal, open tool.
If it does not, the project has still found out exactly
where it breaks — which is worth knowing.

## Sources (checked 30 November 2026)

- Grand View Research, On-Device AI Market Report —
  grandviewresearch.com/industry-analysis/on-device-ai-market-report
- Fortune Business Insights, On-Device AI Market —
  fortunebusinessinsights.com/on-device-ai-market-119732
- Global Market Insights, Digital Twin Market —
  gminsights.com/industry-analysis/digital-twin-market
- MarketsandMarkets, AI-Powered Digital Twin Market —
  marketsandmarkets.com/Market-Reports/ai-powered-digital-twin-market-192694602.html
- Mini IoT / Medium, Edge AI in 2026 —
  miniiot.medium.com/edge-ai-in-2026-why-on-device-models-are-replacing-the-cloud-bdbc71c21144
- Vaniv Studio, Local AI in 2026 —
  vaniv.studio/en/blog/local-ai-2026/
