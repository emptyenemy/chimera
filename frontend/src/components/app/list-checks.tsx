import { Checkbox } from "@/components/ui/checkbox"
import { Field, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field"

/** Сетка флажков по именам списков: выбранные отмечены, `prefix` задаёт id и data-testid. */
export function ListChecks({
  all,
  selected,
  prefix,
  legend,
  onToggle,
}: {
  all: string[]
  selected: string[]
  prefix: string
  legend: string
  onToggle: (name: string, on: boolean) => void
}) {
  const sel = new Set(selected)
  return (
    <FieldSet>
      <FieldLegend className="sr-only">{legend}</FieldLegend>
      <FieldGroup className="grid grid-cols-[repeat(auto-fill,minmax(180px,1fr))] gap-x-4 gap-y-3">
        {all.map((name) => (
          <Field key={name} orientation="horizontal">
            <Checkbox
              id={`${prefix}-${name}`}
              data-testid={`${prefix}-${name}`}
              checked={sel.has(name)}
              onCheckedChange={(on) => onToggle(name, on)}
            />
            <FieldLabel htmlFor={`${prefix}-${name}`} className="font-normal">
              {name}
            </FieldLabel>
          </Field>
        ))}
      </FieldGroup>
    </FieldSet>
  )
}
