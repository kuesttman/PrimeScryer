import type { ComponentProps, ReactNode } from "react";
import type { LucideIcon } from "lucide-react";

import { Badge } from "@/components/ui/badge";
import { cn } from "@/lib/utils";

export function IconBadge({
  icon: Icon,
  label,
  trailing,
  className,
  ...props
}: Pick<ComponentProps<typeof Badge>, "tone" | "className" | "title"> & {
  icon: LucideIcon;
  label: string;
  trailing?: ReactNode;
}) {
  return (
    <Badge
      {...props}
      className={cn("max-w-full whitespace-normal text-start", className)}
    >
      <Icon className="shrink-0" aria-hidden />
      <span className="min-w-0 wrap-anywhere">{label}</span>
      {trailing}
    </Badge>
  );
}
