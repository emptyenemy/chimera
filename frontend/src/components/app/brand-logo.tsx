import { cn } from "cn"
import mark from "../../../../assets/logo/chimera.svg?url"

/** Transparent mask follows the active theme, including light backgrounds. */
export function BrandLogo({ className }: { className?: string }) {
  return (
    <span
      aria-hidden="true"
      className={cn("block size-full bg-current", className)}
      style={{
        mask: `url("${mark}") center / contain no-repeat`,
        WebkitMask: `url("${mark}") center / contain no-repeat`,
      }}
      data-testid="brand-logo"
    />
  )
}
