"use client"

import { useState } from "react"
import type { Answer } from "@/components/planning-coach"
import { PROMPT_STEPS } from "@/lib/prompts"

interface ArtifactPanelProps {
  answers: Answer[]
  activePhase: string
}

const TASK_DETAIL_FIELDS = [
  { key: "criteria", label: "Acceptance Criteria" },
  { key: "edgeCases", label: "Edge Cases" },
  { key: "testSpecs", label: "Test Specs" },
] as const

type TaskDetailField = (typeof TASK_DETAIL_FIELDS)[number]["key"]
type TaskNotes = Partial<Record<TaskDetailField, string>>

function getVal(answers: Answer[], id: string) {
  return answers.find((a) => a.stepId === id)?.value ?? null
}

function parseLines(text: string | null) {
  if (!text) return []
  return text.split("\n").map((l) => l.trim()).filter(Boolean)
}

function SectionHeader({ label, count }: { label: string; count?: number }) {
  return (
    <div className="flex items-center gap-2 pb-2 pt-5 first:pt-0">
      <h4 className="text-xs font-semibold uppercase tracking-widest text-muted-foreground/70">
        {label}
      </h4>
      {count !== undefined && (
        <span className="rounded-full bg-secondary px-1.5 py-0.5 text-xs tabular-nums text-muted-foreground">
          {count}
        </span>
      )}
    </div>
  )
}

function ThesisCard({
  label,
  value,
  accent,
}: {
  label: string
  value: string | null
  accent?: string
}) {
  if (!value) return null
  return (
    <div
      className={`animate-fade-up rounded-lg border px-3 py-2.5 ${accent ?? "border-border bg-card"}`}
    >
      <span className="mb-1 block text-xs font-medium uppercase tracking-wider text-muted-foreground">
        {label}
      </span>
      <p className="text-sm leading-relaxed text-foreground">{value}</p>
    </div>
  )
}

function UseCaseRow({ text, index }: { text: string; index: number }) {
  const match = text.match(/(.+?)\s+can\s+(.+?)\s+so that\s+(.+)/i)
  return (
    <div className="animate-fade-up flex items-start gap-2.5 rounded-md px-2 py-2 transition-colors hover:bg-secondary/50">
      <span className="mt-0.5 flex h-5 w-5 shrink-0 items-center justify-center rounded bg-secondary font-mono text-xs text-muted-foreground">
        {index + 1}
      </span>
      {match ? (
        <p className="min-w-0 text-sm leading-relaxed">
          <span className="font-medium text-primary">{match[1]}</span>
          <span className="text-muted-foreground">{" can "}</span>
          <span className="text-foreground">{match[2]}</span>
          <span className="text-muted-foreground">{" so that "}</span>
          <span className="text-foreground/70">{match[3]}</span>
        </p>
      ) : (
        <p className="min-w-0 text-sm text-foreground">{text}</p>
      )}
    </div>
  )
}

function TaskRow({
  text,
  index,
  selected,
  onSelect,
}: {
  text: string
  index: number
  selected: boolean
  onSelect: () => void
}) {
  const parts = text.split(":")
  const taskModule = parts.length > 1 ? parts[0].trim() : null
  const title = parts.length > 1 ? parts.slice(1).join(":").trim() : text

  return (
    <button
      type="button"
      aria-expanded={selected}
      aria-controls={selected ? `task-detail-${index}` : undefined}
      onClick={onSelect}
      className={`animate-fade-up flex w-full items-start gap-2.5 rounded-md px-2 py-2 text-left transition-all ${
        selected
          ? "bg-primary/10 ring-1 ring-primary/30"
          : "hover:bg-secondary/50"
      }`}
    >
      <span
        className={`mt-0.5 flex h-5 w-5 shrink-0 items-center justify-center rounded font-mono text-xs transition-colors ${
          selected
            ? "bg-primary text-primary-foreground"
            : "bg-secondary text-muted-foreground"
        }`}
      >
        {index + 1}
      </span>
      <div className="min-w-0 flex-1">
        <div className="flex items-center gap-1.5">
          {taskModule && (
            <span className="rounded bg-chart-5/15 px-1.5 py-0.5 font-mono text-xs text-chart-5">
              {taskModule}
            </span>
          )}
        </div>
        <p className="mt-0.5 text-sm text-foreground">{title}</p>
      </div>
      <svg
        width="14"
        height="14"
        viewBox="0 0 14 14"
        fill="none"
        className="mt-1 shrink-0 text-muted-foreground/40"
      >
        <path
          d="M5 3L9 7L5 11"
          stroke="currentColor"
          strokeWidth="1.5"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    </button>
  )
}

function TaskDetail({
  index,
  notes,
  onChange,
}: {
  index: number
  notes?: TaskNotes
  onChange: (field: TaskDetailField, value: string) => void
}) {
  return (
    <div id={`task-detail-${index}`} className="mb-2 space-y-3 rounded-lg border border-primary/20 bg-primary/5 px-3 py-3">
      {TASK_DETAIL_FIELDS.map(({ key, label }) => (
        <label key={key} className="block">
          <span className="mb-1 block text-xs font-medium uppercase tracking-wider text-muted-foreground">
            {label}
          </span>
          <textarea
            rows={2}
            value={notes?.[key] ?? ""}
            onChange={event => onChange(key, event.target.value)}
            className="block w-full resize-y rounded border border-border bg-card px-2 py-1.5 text-base text-foreground focus-visible:border-primary focus-visible:outline-none sm:text-sm"
          />
        </label>
      ))}
    </div>
  )
}

export function ArtifactPanel({ answers, activePhase }: ArtifactPanelProps) {
  const [selectedTask, setSelectedTask] = useState<number | null>(null)
  const [taskNotes, setTaskNotes] = useState<Partial<Record<number, TaskNotes>>>({})

  const problem = getVal(answers, "problem")
  const antithesis = getVal(answers, "antithesis")
  const solution = getVal(answers, "solution")
  const persona = getVal(answers, "persona")
  const scenario = getVal(answers, "scenario")
  const useCases = parseLines(getVal(answers, "use-cases"))
  const constraints = getVal(answers, "constraints")
  const tasks = parseLines(getVal(answers, "tasks"))

  const required = PROMPT_STEPS.filter((s) => s.required)
  const done = required.filter((s) =>
    answers.some((a) => a.stepId === s.id && a.value !== null),
  )
  const progress =
    required.length > 0 ? Math.round((done.length / required.length) * 100) : 0

  const hasAnything = !!(problem || antithesis || solution || persona || scenario || useCases.length || constraints || tasks.length)

  return (
    <div className="flex h-full flex-col">
      {/* Progress bar */}
      <div className="shrink-0 px-4 pt-3 pb-1">
        <div className="flex items-center gap-2">
          <div className="h-1 flex-1 rounded-full bg-secondary">
            <div
              className="h-full rounded-full bg-primary transition-all duration-700 ease-out"
              style={{ width: `${progress}%` }}
            />
          </div>
          <span className="font-mono text-xs text-muted-foreground">{progress}%</span>
        </div>
      </div>

      {/* Content */}
      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-2 [overflow-wrap:anywhere]">
        {!hasAnything ? (
          <div className="flex h-full items-center justify-center">
            <p className="max-w-xs text-center text-sm leading-relaxed text-muted-foreground/40">
              {activePhase === "discover"
                ? "Answer the coach to build your thesis, persona, and north star scenario."
                : "Your plan will build up here as you answer."}
            </p>
          </div>
        ) : (
          <div className="space-y-1 pb-4">
            {(problem || antithesis || solution) && (
              <>
                <SectionHeader label="Thesis" />
                <div className="space-y-2">
                  <ThesisCard label="Problem" value={problem} />
                  <ThesisCard
                    label="Antithesis"
                    value={antithesis}
                    accent="border-chart-4/20 bg-chart-4/5"
                  />
                  <ThesisCard label="Solution" value={solution} />
                </div>
              </>
            )}

            {persona && (
              <>
                <SectionHeader label="User" />
                <div className="animate-fade-up rounded-lg border border-chart-5/20 bg-chart-5/5 px-3 py-2.5">
                  <p className="text-sm leading-relaxed text-foreground">{persona}</p>
                </div>
              </>
            )}

            {scenario && (
              <>
                <SectionHeader label="North Star" />
                <div className="animate-fade-up rounded-lg border border-chart-2/20 bg-chart-2/5 px-3 py-2.5">
                  <p className="text-sm leading-relaxed text-foreground/80">{scenario}</p>
                </div>
              </>
            )}

            {useCases.length > 0 && (
              <>
                <SectionHeader label="Use Cases" count={useCases.length} />
                <div className="space-y-0.5">
                  {useCases.map((uc, i) => (
                    <UseCaseRow key={i} text={uc} index={i} />
                  ))}
                </div>
              </>
            )}

            {constraints && (
              <>
                <SectionHeader label="Stack" />
                <div className="animate-fade-up rounded-lg border border-border bg-card px-3 py-2.5">
                  <p className="font-mono text-xs leading-relaxed text-foreground/80">{constraints}</p>
                </div>
              </>
            )}

            {tasks.length > 0 && (
              <>
                <SectionHeader label="Tasks" count={tasks.length} />
                <div className="space-y-0.5">
                  {tasks.map((t, i) => (
                    <div key={i}>
                      <TaskRow
                        text={t}
                        index={i}
                        selected={selectedTask === i}
                        onSelect={() => setSelectedTask(prev => prev === i ? null : i)}
                      />
                      {selectedTask === i && (
                        <TaskDetail
                          index={i}
                          notes={taskNotes[i]}
                          onChange={(field, value) => setTaskNotes(prev => ({
                            ...prev,
                            [i]: { ...prev[i], [field]: value },
                          }))}
                        />
                      )}
                    </div>
                  ))}
                </div>
              </>
            )}
          </div>
        )}
      </div>
    </div>
  )
}
