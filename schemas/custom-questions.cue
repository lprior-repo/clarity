// Custom Interview Questions Schema
// Place a file named custom-questions.cue in your .intent/ directory
// to add or override interview questions for your project.
//
// Usage: Copy this file to .intent/custom-questions.cue and customize.
// Vet it together with the canonical schema so #Question resolves:
//   cue vet schemas/questions.cue schemas/custom-questions.cue
//
// §17A.1 (MASTER_DOC.md 1102-1103): this file shall NOT define a competing
// #Question contract. It aliases the canonical definition from
// schemas/questions.cue (same `intent` package), so overrides must satisfy
// the canonical field set: id regex, profile, round, perspective, category,
// priority, question, context, example, expected_type, extract_into,
// depends_on, blocks, and a non-empty gates list.
//
// §17A.6 (MASTER_DOC.md 1174-1175): schema_hash declares the canonical
// questions.cue SHA-256 recorded in schemas/manifest.json. The loader fails
// closed with SchemaTrustManifestMismatch on a missing or mismatched hash.
//
// Questions with the same ID as built-in questions will override them,
// strengthening-only (§17A.9.5): required gates must survive, question text
// shall not be blanked, priority shall not be downgraded, and security or
// verification categories shall not be swapped out.
// Questions with new IDs will be added to the appropriate profile/round.

package intent

// Canonical questions.cue hash from schemas/manifest.json.
schema_hash: "c484413dad6c509e67f2dbc3f78fe9d2f33fc7fe951420e16434e8c9ef009c03"

// #Question is provided by schemas/questions.cue (canonical, package intent).
// Do not redefine it here; a competing definition would launder unvalidated
// override shapes past the canonical contract.

// Custom questions structure - simpler than the full questions database
// Only include the profiles and rounds you want to customize
#CustomQuestions: {
	// Optional: Add or override questions for specific profiles
	"rust-cli"?:           #ProfileCustom
	"rust-library"?:       #ProfileCustom
	"rust-web-service"?:   #ProfileCustom
	"rust-async-service"?: #ProfileCustom
	"rust-storage"?:       #ProfileCustom
	"rust-ui"?:            #ProfileCustom
	"rust-refactor"?:      #ProfileCustom

	// Optional: Add or override common questions (rounds 3-5)
	common?: #CommonCustom
}

#ProfileCustom: {
	round_1?: [...#Question]
	round_2?: [...#Question]
}

#CommonCustom: {
	round_3?: [...#Question]
	round_4?: [...#Question]
	round_5?: [...#Question]
}

// The exported custom questions
// Users should define this in their .intent/custom-questions.cue
custom_questions: #CustomQuestions & {
	// Example: Override a canonical question (same ID = override, must keep
	// canonical shape including profile and required gates)
	// "rust-web-service": {
	// 	round_1: [
	// 		{
	// 			id:          "q-rust-web-service-primary-purpose"  // Same ID = override
	// 			profile:     "rust-web-service"
	// 			round:       1
	// 			perspective: "user"
	// 			category:    "happy_path"
	// 			priority:    "critical"
	// 			question:    "What is the PRIMARY purpose of this API?"
	// 			context:     "Customized for our project"
	// 			example:     "Our custom example"
	// 			gates:       [{gate_id: "required-fields"}]
	// 		},
	// 	]
	// }

	// Example: Add a new question (new ID = addition)
	// "rust-web-service": {
	// 	round_1: [
	// 		{
	// 			id:          "q-rust-web-service-deps"  // New ID = add
	// 			profile:     "rust-web-service"
	// 			round:       1
	// 			perspective: "developer"
	// 			category:    "dependency"
	// 			priority:    "important"
	// 			question:    "What external services does this API depend on?"
	// 			context:     "Company-specific integration question"
	// 			example:     "Auth0, Stripe, SendGrid"
	// 			extract_into: ["dependencies"]
	// 			gates:       [{gate_id: "cue-spec"}]
	// 		},
	// 	]
	// }
}
