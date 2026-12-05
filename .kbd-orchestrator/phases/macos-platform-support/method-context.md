# Derived method context

Method: VLBV (project-pin); phase: macos-platform-support; revision: 33; status: RESOLVED_REFERENCES.

This is a recovery index, not execution permission. Resolve current canonical decisions and contract before dependent action.

```json
{
  "schemaVersion": 1,
  "kind": "kbd.derived-method-context",
  "generatedAt": "2026-12-05T19:40:22.606Z",
  "authority": "derived-read-only-index; canonical signed decisions, phase binding, contract and governing host policy remain authority",
  "projectId": "3dcc936a-fc33-4055-871c-fbfaeee6f50b",
  "runId": "macos-platform-support-20261205T190111Z",
  "phaseId": "macos-platform-support",
  "sourceRevision": 33,
  "phaseDirectory": ".kbd-orchestrator/phases/macos-platform-support",
  "contract": {
    "path": ".kbd-orchestrator/phases/macos-platform-support/adopted-contract.json",
    "observation": "observed",
    "sha256": "d350e93fbe697dcde57acb45f329985a7bda9ba36432f798b23801fa3b356db4",
    "contractDigest": "acf8c30f8956612c6407f8020b14572364b1b105d2fcd33ec745d410941871d2",
    "binding": {
      "contractPath": ".kbd-orchestrator/phases/macos-platform-support/adopted-contract.json",
      "contractDigest": "acf8c30f8956612c6407f8020b14572364b1b105d2fcd33ec745d410941871d2",
      "scenarioDigests": {
        "SCN-LINUX-1": "dedc75864ea2e7a39a2f932ea203605c97a9f3a642d0f4778be433903a346f83",
        "SCN-MAC-BUILD-1": "423a3fc39de3df1f5247dc7856ea3b8183039ead8cc5484796f38001687c3f25",
        "SCN-MAC-CI-1": "ccd40f236f0a6a3b11918084c4d8c1f3126e371f7f1ef6a558e55e39bc333528",
        "SCN-MAC-COMPAT-1": "2bb8f7203bd859009f385b39649bff1aad9306a73d87bc2eef68014440c651ac",
        "SCN-MAC-DEMO-1": "490d8b9a85a2514e30e807d8893665e98c6d0aca6355f36161d554baa22fc05e",
        "SCN-MAC-DOCS-1": "2344d90204a0c1542cf815d7b702677021c7c3a08d21912b8e43599f0699fcac",
        "SCN-MAC-RELEASE-1": "017ec0e339e4b4a43e754e05378a2fe1f881e2b6dc2528a3bb1fffb52567b3e0",
        "SCN-MAC-SHARD-1": "664212edc2d273074c1535bab4611af68c38297d6603e9f205db4251be459e8f",
        "SCN-MAC-SHUTDOWN-1": "8238859240c28a0fd55c7d2256363592f0a2ee21eb3c960d73eaea49a37054fb",
        "SCN-MAC-STATS-1": "2dc2f6bbfc40c38d489f9046f6db544a1bc42d937d0f87826b0523f84fa06fa8"
      },
      "planRevision": 1,
      "adoptionDecisionId": "contract-adoption-macos-platform-support-acf8c30f",
      "bindingRevision": 1
    },
    "identity": {
      "projectId": "3dcc936a-fc33-4055-871c-fbfaeee6f50b",
      "runId": "macos-platform-support-20261205T190111Z",
      "phaseId": "macos-platform-support",
      "planRevision": 1,
      "contractDigest": "acf8c30f8956612c6407f8020b14572364b1b105d2fcd33ec745d410941871d2"
    }
  },
  "selectedMethod": "VLBV",
  "methodSource": "project-pin",
  "deviation": null,
  "methodDecision": null,
  "retiredMethods": [],
  "references": [],
  "includedValue": [
    "macOS build and unit tests",
    "macOS LiveKit compatibility",
    "macOS real use in the browser demo",
    "Multi-shard connections served on macOS",
    "Real process and node stats on macOS",
    "Graceful shutdown on macOS",
    "Linux unchanged",
    "macOS CI job",
    "Apple Silicon release and install",
    "Docs state macOS support"
  ],
  "exclusions": [
    "Performance parity and macOS benchmarks (bench/ stays Linux-only)",
    "Intel Macs (x86_64-apple-darwin)",
    "Cluster split-brain scripts on macOS",
    "Docker on macOS as the delivery path",
    "Single-accept listener redesign unless B4 shows misrouting",
    "Even load spreading across shards on macOS"
  ],
  "stage": "plan",
  "stageAuthority": {
    "operations": [
      "discover/define/plan within governing policy"
    ],
    "implementationComplete": false,
    "verificationAuthority": "separately authorized whole-value-phase boundary required; this index grants none",
    "executableTestAuthoring": "governed by host policy; where that policy is production-first, defer until the complete agreed production work"
  },
  "governingInstructions": [
    {
      "path": "AGENTS.md",
      "observation": "observed",
      "sha256": "c93e42ac31ca25df0de1d92ed9943e3e144649075734cc7ac61fab95b81671f8"
    },
    {
      "path": "CLAUDE.md",
      "observation": "observed",
      "sha256": "c93e42ac31ca25df0de1d92ed9943e3e144649075734cc7ac61fab95b81671f8"
    },
    {
      "path": ".kbd-orchestrator/constraints.md",
      "observation": "observed",
      "sha256": "ac3badd89957810354f7bf388dd999acaaa18f48d66d5f0317c26dce08094bf6"
    }
  ],
  "effectiveRules": {
    "harness": null,
    "profile": "not-found",
    "files": [
      "AGENTS.md",
      "CLAUDE.md",
      ".kbd-orchestrator/constraints.md"
    ],
    "shadowing": null
  },
  "policyConflicts": [],
  "candidateAndEvidence": {
    "freshness": "Per-scenario invalidationKeys; only affected evidence is invalidated, and history is preserved.",
    "paths": [
      ".kbd-orchestrator/phases/macos-platform-support/boundary-results.json",
      ".kbd-orchestrator/phases/macos-platform-support/evidence/"
    ]
  },
  "budgets": {
    "adopted": {
      "timeMinutes": 240,
      "toolCalls": 400,
      "repairAttempts": 2,
      "noProgressLimit": 3,
      "tokenBudget": "UNKNOWN",
      "tokenFallback": "toolCalls ceiling",
      "exhaustion": "checkpoint + BLOCKED; never silent PASS"
    },
    "consumption": "UNKNOWN; recover original canonical/evidence receipts before execution"
  },
  "unresolved": {
    "boundaryObligations": {},
    "blockers": [],
    "instruction": "Unknown side effects require reconciliation before retry, not a fresh attempt assumption."
  },
  "preserve": [
    "latest non-superseded method decision and retiredMethods; old commands/memory are context only",
    "original contract snapshots, evidence and source/build/configuration/fixture/assertion identity",
    "all budget consumption/high-water marks, including UNKNOWN prior usage; never reset on recovery",
    "unresolved effects and cleanup/receipt obligations; reconcile uncertain effects before retry"
  ],
  "hostCapabilities": {
    "platform": "darwin",
    "nodeVersion": "v24.21.0",
    "observedInterfaces": [
      "canonical status",
      "typed phase disposition",
      "project-owned file identity"
    ],
    "executionInterception": "not provided by this helper",
    "commandInventoryIsPermission": false
  },
  "control": {
    "mode": "instruction-only",
    "observed": [
      "canonical references and file identities"
    ],
    "enforced": [
      "only named existing signed runtime mutations; no generic shell/tool interception claimed"
    ],
    "unsupported": [
      "universal model obedience or arbitrary tool interception"
    ]
  },
  "status": "RESOLVED_REFERENCES",
  "blockers": []
}
```
