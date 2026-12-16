//! Roles and categories from `MASTER_DOC.md` §14A.6. Empty lists are unavailable evidence.
pub struct Role {
  pub name: &'static str,
  pub focus: &'static str,
  pub categories: &'static [(&'static str, &'static [usize])],
}
pub const ROLES: &[Role] = &[
  Role {
    name: "sre",
    focus: "Request crash recovery tests, lock histories and operational measurements.",
    categories: &[
      ("recovery", &[2]),
      ("durability", &[3]),
      ("concurrency", &[9]),
      ("observability", &[]),
      ("blast-radius", &[]),
    ],
  },
  Role {
    name: "architect",
    focus: "Trace invariants to the contract. Request reducer, boundary and dependency evidence.",
    categories: &[
      ("domain-model", &[1, 5]),
      ("reducer-purity", &[]),
      ("invariants", &[14]),
      ("type-boundaries", &[]),
      ("dependency-direction", &[]),
    ],
  },
  Role {
    name: "wardley",
    focus: "Compare user value with alternatives, commodity assumptions and delivery order.",
    categories: &[
      ("user-value", &[1, 3, 6]),
      ("build-buy", &[5, 6]),
      ("commodity-boundaries", &[5, 7]),
      ("strategic-sequencing", &[5, 6, 7]),
    ],
  },
  Role {
    name: "munger",
    focus: "Challenge assumptions and incentives. Check whether secondary failures are addressed.",
    categories: &[
      ("inversion", &[2]),
      ("incentives", &[4, 13]),
      ("second-order-effects", &[2, 11, 12, 13]),
      ("pre-mortem", &[2, 12]),
    ],
  },
  Role {
    name: "security",
    focus: "Request privacy, redaction, path handling and consent evidence for this revision.",
    categories: &[
      ("secrets", &[0]),
      ("prompt-injection", &[]),
      ("path-safety", &[6]),
      ("raw-export", &[7]),
      ("bd-privacy", &[]),
      ("override-poisoning", &[]),
    ],
  },
  Role {
    name: "test",
    focus: "Trace acceptance criteria to tests. Request actual test results and property evidence.",
    categories: &[
      ("atdd", &[14]),
      ("behavior-coverage", &[8, 9, 12, 14]),
      ("property-tests", &[]),
      ("deterministic-assertions", &[9, 14]),
      ("mutation-resistance", &[]),
    ],
  },
];
