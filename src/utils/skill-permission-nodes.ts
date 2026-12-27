import type { PermissionState, SkillsPermissions } from "@/components/permissions/types"

/**
 * Tree nodes of the skill permissions. An id is the level and the key the
 * permission is stored under, so no name has to be taken apart: names of skills
 * and tools may contain "__" themselves.
 */
type Level = "source" | "skill" | "tool"

export const sourceNode = (path: string) => `source:${path}`
export const skillNode = (skill: string) => `skill:${skill}`
export const toolNode = (skill: string, tool: string) => `tool:${skill}__${tool}`

/** The level and key to store a permission of this node under. */
export function nodeTarget(id: string): { level: Level; key: string } | null {
  const [, level, key] = /^(source|skill|tool):(.+)$/s.exec(id) ?? []
  return level ? { level: level as Level, key } : null
}

/** The stored permissions by node id. */
export function permissionsByNode(permissions: SkillsPermissions): Record<string, PermissionState> {
  const levels = { source: permissions.sources, skill: permissions.skills, tool: permissions.tools }
  return Object.fromEntries(
    Object.entries(levels).flatMap(([level, stored]) =>
      Object.entries(stored ?? {}).map(([key, state]) => [`${level}:${key}`, state])
    )
  )
}
