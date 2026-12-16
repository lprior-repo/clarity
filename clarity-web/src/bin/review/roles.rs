//! Roles and categories from `MASTER_DOC.md` §14A.6. Each category selects a
//! typed event/artifact family from the committed session log; genuinely
//! missing evidence stays unavailable instead of borrowing KIRK section slots.
pub struct Category {
  pub name: &'static str,
  /// Canonical event types that can prove this category (§14A.6 families).
  pub event_types: &'static [&'static str],
}

pub struct Role {
  pub name: &'static str,
  pub focus: &'static str,
  pub categories: &'static [Category],
}

pub const ROLES: &[Role] = &[
  Role {
    name: "sre",
    focus: "Request crash recovery tests, lock histories and operational measurements.",
    categories: &[
      Category {
        name: "recovery",
        event_types: &[
          "RecoveredDegraded",
          "AiEffectAmbiguous",
          "JsonlProjectionFailed",
          "InterviewAborted",
        ],
      },
      Category {
        name: "durability",
        event_types: &[
          "JsonlProjectionWritten",
          "JsonlProjectionFailed",
          "RawExportWritten",
        ],
      },
      Category {
        name: "concurrency",
        event_types: &[
          "SessionLockAcquired",
          "SessionLockReleased",
          "SessionLockRefreshed",
        ],
      },
      Category {
        name: "observability",
        event_types: &[
          "GatePassed",
          "GateFailed",
          "AiCallRequested",
          "AiJsonRepairSucceeded",
          "AiJsonRepairFailed",
        ],
      },
      Category {
        name: "blast-radius",
        event_types: &["InterviewExhausted", "BdEmitPartial", "BdEmitFailed"],
      },
    ],
  },
  Role {
    name: "architect",
    focus: "Trace invariants to the contract. Request reducer, boundary and dependency evidence.",
    categories: &[
      Category {
        name: "domain-model",
        event_types: &[
          "KirkCompiled",
          "InterviewStarted",
          "NormalQuestioningFrozen",
        ],
      },
      Category {
        name: "reducer-purity",
        event_types: &[
          "CueSpecCompiled",
          "CueSpecValidated",
          "EnhancedBeadsValidated",
          "NormalQuestioningFrozen",
        ],
      },
      Category {
        name: "invariants",
        event_types: &["GatePassed", "GateFailed", "GateRecheckRequested"],
      },
      Category {
        name: "type-boundaries",
        event_types: &[
          "CueSpecValidated",
          "EnhancedBeadsValidated",
          "SkipAttempted",
        ],
      },
      Category {
        name: "dependency-direction",
        event_types: &["BdCreateRequested", "BdBeadCreated", "BdEmitCompleted"],
      },
    ],
  },
  Role {
    name: "wardley",
    focus: "Compare user value with alternatives, commodity assumptions and delivery order.",
    categories: &[
      Category {
        name: "user-value",
        event_types: &["KirkCompiled", "GatePassed"],
      },
      Category {
        name: "build-buy",
        event_types: &["KirkCompiled", "CueSpecValidated"],
      },
      Category {
        name: "commodity-boundaries",
        event_types: &["KirkCompiled", "EnhancedBeadsValidated"],
      },
      Category {
        name: "strategic-sequencing",
        event_types: &["KirkCompiled", "BeadsGenerated", "BdCreateRequested"],
      },
    ],
  },
  Role {
    name: "munger",
    focus: "Challenge assumptions and incentives. Check whether secondary failures are addressed.",
    categories: &[
      Category {
        name: "inversion",
        event_types: &["PmeFailureCategoriesMapped"],
      },
      Category {
        name: "incentives",
        event_types: &["PmeHumanLimitationsModeled", "PmeNfrTradeoffsRecorded"],
      },
      Category {
        name: "second-order-effects",
        event_types: &["PmeFailureCategoriesMapped", "PmeNfrTradeoffsRecorded"],
      },
      Category {
        name: "pre-mortem",
        event_types: &[
          "PmeHumanLimitationsModeled",
          "InterviewExhausted",
          "GateFailed",
        ],
      },
    ],
  },
  Role {
    name: "security",
    focus: "Request privacy, redaction, path handling and consent evidence for this revision.",
    categories: &[
      Category {
        name: "secrets",
        event_types: &[
          "RawExportRequested",
          "RawExportWritten",
          "SanitizedExportWritten",
        ],
      },
      Category {
        name: "prompt-injection",
        event_types: &[
          "AiCallRequested",
          "AiJsonRepairSucceeded",
          "AiJsonRepairFailed",
          "AiCallFailed",
        ],
      },
      Category {
        name: "path-safety",
        event_types: &["RawExportRequested", "RawExportWritten"],
      },
      Category {
        name: "raw-export",
        event_types: &[
          "RawExportRequested",
          "RawExportWritten",
          "SanitizedExportWritten",
        ],
      },
      Category {
        name: "bd-privacy",
        event_types: &["BdCreateRequested", "BdBeadCreated", "BdEmitCompleted"],
      },
      Category {
        name: "override-poisoning",
        event_types: &["SkipAttempted", "GatePassed", "GateFailed"],
      },
    ],
  },
  Role {
    name: "test",
    focus: "Trace acceptance criteria to tests. Request actual test results and property evidence.",
    categories: &[
      Category {
        name: "atdd",
        event_types: &["GatePassed", "EnhancedBeadsValidated"],
      },
      Category {
        name: "behavior-coverage",
        event_types: &["GatePassed", "GateFailed", "EnhancedBeadsValidated"],
      },
      Category {
        name: "property-tests",
        event_types: &[
          "EnhancedBeadsValidated",
          "BeadsGenerated",
          "GateRecheckRequested",
        ],
      },
      Category {
        name: "deterministic-assertions",
        event_types: &["GatePassed", "CueSpecValidated"],
      },
      Category {
        name: "mutation-resistance",
        event_types: &["GateRecheckRequested", "GateFailed", "InterviewExhausted"],
      },
    ],
  },
];

#[cfg(test)]
mod tests {
  use super::ROLES;

  #[test]
  fn every_role_category_carries_a_nonempty_event_family() {
    for role in ROLES {
      assert!(
        !role.categories.is_empty(),
        "{} has no categories",
        role.name
      );
      for category in role.categories {
        assert!(
          !category.event_types.is_empty(),
          "{} category {} has an empty family",
          role.name,
          category.name
        );
      }
    }
  }

  #[test]
  fn six_roles_are_present() {
    let names: Vec<_> = ROLES.iter().map(|role| role.name).collect();
    assert_eq!(
      names,
      vec!["sre", "architect", "wardley", "munger", "security", "test"]
    );
  }
}
