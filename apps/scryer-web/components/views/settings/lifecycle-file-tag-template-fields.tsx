import { CheckboxField } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { VIDEO_CODEC_CHOICES } from "@/lib/constants/quality-profiles";
import { useTranslate } from "@/lib/context/translate-context";
import type { FileTagTemplateParameters } from "@/lib/utils/lifecycle-file-tag-templates";

export function LifecycleFileTagTemplateFields({
  parameters,
  onChange,
}: {
  parameters: FileTagTemplateParameters;
  onChange: (parameters: FileTagTemplateParameters) => void;
}) {
  const t = useTranslate();
  if (parameters.kind === "NONSTANDARD_CODEC") {
    return (
      <fieldset className="space-y-2">
        <legend className="mb-2 font-medium">
          {t("fileTags.allowedCodecs")}
        </legend>
        <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
          {VIDEO_CODEC_CHOICES.map(({ value: codec, label }) => (
            <CheckboxField
              key={codec}
              id={`lifecycle-file-tag-codec-${codec}`}
              size="compact"
              label={label}
              checked={parameters.codecs.includes(codec)}
              onCheckedChange={(checked) =>
                onChange({
                  ...parameters,
                  codecs:
                    checked === true
                      ? [...parameters.codecs, codec]
                      : parameters.codecs.filter((value) => value !== codec),
                })
              }
            />
          ))}
        </div>
      </fieldset>
    );
  }

  const medium = parameters.kind === "MISSING_MEDIUM" ? parameters : undefined;
  return (
    <div className="grid gap-4 sm:grid-cols-2">
      <TemplateNumber
        id="min-height"
        label={t("fileTags.minimumHeight")}
        value={parameters.minHeight}
        required={Boolean(medium)}
        onChange={(minHeight) => onChange({ ...parameters, minHeight })}
      />
      {medium ? (
        <TemplateNumber
          id="max-height"
          label={t("fileTags.maximumHeight")}
          value={medium.maxHeight}
          required
          onChange={(maxHeight) => onChange({ ...medium, maxHeight })}
        />
      ) : null}
      <TemplateNumber
        id="min-bitrate"
        label={t("fileTags.minimumVideoBitrate")}
        value={parameters.minMbps}
        fractional
        onChange={(minMbps) => onChange({ ...parameters, minMbps })}
      />
      {medium ? (
        <TemplateNumber
          id="max-bitrate"
          label={t("fileTags.maximumVideoBitrate")}
          value={medium.maxMbps}
          fractional
          onChange={(maxMbps) => onChange({ ...medium, maxMbps })}
        />
      ) : null}
      <p className="text-xs text-muted-foreground sm:col-span-2">
        {medium
          ? t("fileTags.mediumTemplateHelp")
          : t("fileTags.lowQualityTemplateHelp")}
      </p>
    </div>
  );
}

function TemplateNumber({
  id,
  label,
  value,
  required,
  fractional,
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  required?: boolean;
  fractional?: boolean;
  onChange: (value: string) => void;
}) {
  const inputId = `lifecycle-file-tag-${id}`;
  return (
    <div className="space-y-2">
      <Label htmlFor={inputId}>{label}</Label>
      <Input
        id={inputId}
        type="number"
        min={fractional ? 0.001 : 1}
        step={fractional ? 0.001 : 1}
        inputMode={fractional ? "decimal" : "numeric"}
        required={required}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  );
}
