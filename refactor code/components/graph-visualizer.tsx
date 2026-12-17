"use client"

import { useMemo, useEffect, useLayoutEffect, useRef, useState, useCallback } from "react"
import type { Answer } from "@/components/planning-coach"

interface GraphNode {
  id: string
  label: string
  group: "thesis" | "persona" | "scenario" | "usecase" | "task"
  x: number
  y: number
}

interface GraphEdge {
  from: string
  to: string
}

const GROUP_COLORS: Record<string, string> = {
  thesis: "hsl(221, 83%, 53%)",
  persona: "hsl(262, 83%, 58%)",
  scenario: "hsl(142, 71%, 45%)",
  usecase: "hsl(38, 92%, 50%)",
  task: "hsl(0, 72%, 51%)",
}

const GROUP_BG: Record<string, string> = {
  thesis: "hsl(221, 83%, 53%, 0.15)",
  persona: "hsl(262, 83%, 58%, 0.15)",
  scenario: "hsl(142, 71%, 45%, 0.15)",
  usecase: "hsl(38, 92%, 50%, 0.15)",
  task: "hsl(0, 72%, 51%, 0.15)",
}

function parseLines(text: string | null) {
  if (!text) return []
  return text.split("\n").map((l) => l.trim()).filter(Boolean)
}

function getVal(answers: Answer[], id: string) {
  return answers.find((a) => a.stepId === id)?.value ?? null
}

export function GraphVisualizer({ answers }: { answers: Answer[] }) {
  const canvasRef = useRef<HTMLCanvasElement>(null)
  const containerRef = useRef<HTMLDivElement>(null)
  const particlesRef = useRef<{ edge: number; t: number; speed: number }[]>([])
  const [hoveredNode, setHoveredNode] = useState<string | null>(null)
  const [dimensions, setDimensions] = useState({ w: 0, h: 0 })
  const isVisible = dimensions.w > 0 && dimensions.h > 0

  const { nodes, edges, nodesById, width, height } = useMemo(() => {
    const n: GraphNode[] = []
    const e: GraphEdge[] = []
    const useCases = parseLines(getVal(answers, "use-cases"))
    const tasks = parseLines(getVal(answers, "tasks"))
    const useCaseSpacing = 104
    const taskSpacing = 96
    const width = Math.max(
      dimensions.w,
      280,
      104 + (useCases.length - 1) * useCaseSpacing,
      104 + (tasks.length - 1) * taskSpacing,
    )
    const cx = width / 2
    const sideOffset = Math.min(160, cx - 52)

    // Thesis nodes in top center cluster
    const problem = getVal(answers, "problem")
    const antithesis = getVal(answers, "antithesis")
    const solution = getVal(answers, "solution")

    if (problem) n.push({ id: "problem", label: "Problem", group: "thesis", x: cx - 80, y: 60 })
    if (antithesis) {
      n.push({ id: "antithesis", label: "Antithesis", group: "thesis", x: cx + 80, y: 60 })
      e.push({ from: "problem", to: "antithesis" })
    }
    if (solution) {
      n.push({ id: "solution", label: "Solution", group: "thesis", x: cx, y: 130 })
      if (problem) e.push({ from: "problem", to: "solution" })
      if (antithesis) e.push({ from: "antithesis", to: "solution" })
    }

    // Persona
    const persona = getVal(answers, "persona")
    if (persona) {
      n.push({ id: "persona", label: "User", group: "persona", x: cx - sideOffset, y: 200 })
      if (solution) e.push({ from: "solution", to: "persona" })
    }

    // Scenario
    const scenario = getVal(answers, "scenario")
    if (scenario) {
      n.push({ id: "scenario", label: "North Star", group: "scenario", x: cx + sideOffset, y: 200 })
      if (persona) e.push({ from: "persona", to: "scenario" })
      if (solution) e.push({ from: "solution", to: "scenario" })
    }

    // Use cases -- fan out below
    const ucStartX = cx - ((useCases.length - 1) * useCaseSpacing) / 2
    useCases.forEach((uc, i) => {
      const id = `uc-${i}`
      const short = uc.length > 20 ? uc.slice(0, 18) + ".." : uc
      n.push({ id, label: short, group: "usecase", x: ucStartX + i * useCaseSpacing, y: 300 })
      if (scenario) e.push({ from: "scenario", to: id })
    })

    // Tasks -- fan out at bottom
    const tStartX = cx - ((tasks.length - 1) * taskSpacing) / 2
    tasks.forEach((t, i) => {
      const id = `task-${i}`
      const parts = t.split(":")
      const short = parts.length > 1 ? parts[0].trim() : t.slice(0, 14)
      n.push({ id, label: short, group: "task", x: tStartX + i * taskSpacing, y: 400 })
      // Link to nearest use case or scenario
      if (useCases.length > 0) {
        const ucIdx = Math.min(i, useCases.length - 1)
        e.push({ from: `uc-${ucIdx}`, to: id })
      } else if (scenario) {
        e.push({ from: "scenario", to: id })
      }
    })

    const height = n.reduce((bottom, node) => Math.max(bottom, node.y + 48), dimensions.h)
    return { nodes: n, edges: e, nodesById: new Map(n.map(node => [node.id, node])), width, height }
  }, [answers, dimensions])

  // Capture dimensions before first paint to prevent flash, then keep synced
  useLayoutEffect(() => {
    const container = containerRef.current
    if (!container) return
    const resize = (w: number, h: number) => {
      setDimensions(prev => prev.w === w && prev.h === h ? prev : { w, h })
    }
    resize(container.clientWidth, container.clientHeight)
    const observer = new ResizeObserver(() => resize(container.clientWidth, container.clientHeight))
    observer.observe(container)
    return () => observer.disconnect()
  }, [])

  // Spawn particles
  useEffect(() => {
    if (!isVisible || edges.length === 0) return
    const interval = setInterval(() => {
      const edgeIdx = Math.floor(Math.random() * edges.length)
      particlesRef.current.push({ edge: edgeIdx, t: 0, speed: 0.008 + Math.random() * 0.006 })
      if (particlesRef.current.length > 30) particlesRef.current.shift()
    }, 400)
    return () => clearInterval(interval)
  }, [isVisible, edges.length])

  // Canvas render loop
  const render = useCallback(() => {
    const canvas = canvasRef.current
    const container = containerRef.current
    if (!canvas || !container) return
    const ctx = canvas.getContext("2d")
    if (!ctx) return
    const dpr = window.devicePixelRatio || 1
    const { w, h } = dimensions
    const { scrollLeft: x, scrollTop: y } = container
    const pixelWidth = Math.round(w * dpr)
    const pixelHeight = Math.round(h * dpr)
    if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
      canvas.width = pixelWidth
      canvas.height = pixelHeight
    }
    ctx.setTransform(dpr, 0, 0, dpr, -x * dpr, -y * dpr)
    ctx.clearRect(x, y, w, h)

    // Draw edges
    edges.forEach((edge) => {
      const fromNode = nodesById.get(edge.from)
      const toNode = nodesById.get(edge.to)
      if (!fromNode || !toNode) return
      ctx.beginPath()
      ctx.moveTo(fromNode.x, fromNode.y)
      ctx.lineTo(toNode.x, toNode.y)
      ctx.strokeStyle = "hsl(0, 0%, 20%)"
      ctx.lineWidth = 1
      ctx.stroke()
    })

    // Draw particles
    particlesRef.current = particlesRef.current.filter((p) => p.t <= 1)
    particlesRef.current.forEach((p) => {
      p.t += p.speed
      const edge = edges[p.edge]
      if (!edge) return
      const fromNode = nodesById.get(edge.from)
      const toNode = nodesById.get(edge.to)
      if (!fromNode || !toNode) return
      const x = fromNode.x + (toNode.x - fromNode.x) * p.t
      const y = fromNode.y + (toNode.y - fromNode.y) * p.t
      const alpha = p.t < 0.1 ? p.t / 0.1 : p.t > 0.9 ? (1 - p.t) / 0.1 : 1
      ctx.beginPath()
      ctx.arc(x, y, 2, 0, Math.PI * 2)
      ctx.fillStyle = `hsl(221, 83%, 53%, ${alpha * 0.8})`
      ctx.fill()
      // Glow
      ctx.beginPath()
      ctx.arc(x, y, 6, 0, Math.PI * 2)
      ctx.fillStyle = `hsl(221, 83%, 53%, ${alpha * 0.15})`
      ctx.fill()
    })

    // Draw nodes
    nodes.forEach((node) => {
      if (node.x < x - 48 || node.x > x + w + 48 || node.y < y - 48 || node.y > y + h + 48) return
      const isHovered = hoveredNode === node.id
      const radius = isHovered ? 22 : 18
      const color = GROUP_COLORS[node.group]
      const bg = GROUP_BG[node.group]

      // Glow
      if (isHovered) {
        ctx.beginPath()
        ctx.arc(node.x, node.y, 30, 0, Math.PI * 2)
        ctx.fillStyle = bg
        ctx.fill()
      }

      // Circle
      ctx.beginPath()
      ctx.arc(node.x, node.y, radius, 0, Math.PI * 2)
      ctx.fillStyle = bg
      ctx.fill()
      ctx.strokeStyle = color
      ctx.lineWidth = isHovered ? 2 : 1.5
      ctx.stroke()

      // Label
      ctx.font = `${isHovered ? 11 : 10}px var(--font-inter), system-ui, sans-serif`
      ctx.fillStyle = "hsl(0, 0%, 80%)"
      ctx.textAlign = "center"
      ctx.fillText(node.label, node.x, node.y + radius + 14, 90)
    })

  }, [nodes, edges, nodesById, dimensions, hoveredNode])

  useEffect(() => {
    const container = containerRef.current
    if (!container || !isVisible || nodes.length === 0) return
    const animated = edges.length > 0
    let frame: number
    const draw = () => {
      render()
      if (animated) frame = requestAnimationFrame(draw)
    }
    frame = requestAnimationFrame(draw)
    if (!animated) container.addEventListener("scroll", render, { passive: true })
    return () => {
      cancelAnimationFrame(frame)
      if (!animated) container.removeEventListener("scroll", render)
    }
  }, [isVisible, nodes.length, edges.length, render])

  // Hit detection for hover
  const handleMouseMove = useCallback(
    (e: React.MouseEvent<HTMLCanvasElement>) => {
      const rect = canvasRef.current?.getBoundingClientRect()
      const container = containerRef.current
      if (!rect || !container) return
      const mx = e.clientX - rect.left + container.scrollLeft
      const my = e.clientY - rect.top + container.scrollTop
      const hit = nodes.find((n) => Math.hypot(n.x - mx, n.y - my) < 22)
      setHoveredNode(hit?.id ?? null)
    },
    [nodes],
  )

  return (
    <div className="flex h-full flex-col">
      <div ref={containerRef} role="region" aria-label="Plan graph" className="min-h-0 flex-1 overflow-auto" tabIndex={nodes.length > 0 ? 0 : undefined}>
        {nodes.length === 0 ? (
          <div className="flex h-full items-center justify-center px-3 text-center">
            <p className="text-sm text-muted-foreground/40">Answer questions to see your plan graph grow</p>
          </div>
        ) : (
          <div style={{ width, height }}>
            <canvas
              ref={canvasRef}
              style={{ width: dimensions.w, height: dimensions.h }}
              className="sticky left-0 top-0 cursor-crosshair"
              onMouseMove={handleMouseMove}
              onMouseLeave={() => setHoveredNode(null)}
            />
          </div>
        )}
      </div>
      {nodes.length > 0 && (
        <div className="flex shrink-0 flex-wrap gap-x-3 gap-y-1 border-t border-border px-3 py-2">
          {Object.entries(GROUP_COLORS).map(([key, color]) => (
            <div key={key} className="flex items-center gap-1.5">
              <span className="inline-block h-2.5 w-2.5 rounded-full" style={{ backgroundColor: color }} />
              <span className="font-mono text-xs capitalize text-muted-foreground/60">{key}</span>
            </div>
          ))}
        </div>
      )}
    </div>
  )
}
