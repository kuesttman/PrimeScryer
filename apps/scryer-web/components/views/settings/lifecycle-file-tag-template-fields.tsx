import { CheckboxField } from "@/components/ui/checkbox";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { SingleSelectField } from "@/components/ui/select";
import { useTranslate } from "@/lib/context/translate-context";
import {
  FILE_TAG_AUDIO_CHOICES,
  FILE_TAG_CONTAINER_CHOICES,
  FILE_TAG_RESOLUTION_CHOICES,
  fileTagVideoChoices,
  LOW_QUALITY_RESOLUTION_CHOICES,
  type FileTagTemplateParameters,
} from "@/lib/utils/lifecycle-file-tag-templates";

export function LifecycleFileTagTemplateFields({
  parameters,
  onChange,
}: {
  parameters: FileTagTemplateParameters;
  onChange: (parameters: FileTagTemplateParameters) => void;
}) {
  const t = useTranslate();
  if ("codecs" in parameters || parameters.kind === "LEGACY_CONTAINER") {
    const codec = "codecs" in parameters;
    const choices = codec
      ? parameters.kind === "UNSUPPORTED_AUDIO_CODEC"
        ? FILE_TAG_AUDIO_CHOICES
        : fileTagVideoChoices(parameters.codecs)
      : FILE_TAG_CONTAINER_CHOICES.map((value) => ({ value, label: value }));
    const selected = codec ? parameters.codecs : parameters.containers;
    const followed =
      parameters.kind !== "NONSTANDARD_CODEC" &&
      parameters.libraryRules === true;
    const source =
      parameters.kind === "NONSTANDARD_CODEC" ? null : (
        <div className="space-y-2">
          <SingleSelectField
            id="lifecycle-file-tag-format-source"
            label={t("fileTags.formatSource")}
            options={[
              { value: "LIBRARY", label: t("fileTags.libraryRules") },
              { value: "OWN", label: t("fileTags.ownList") },
            ]}
            value={followed ? "LIBRARY" : "OWN"}
            required
            onValueChange={(value) => {
              const { libraryRules: _, ...own } = parameters;
              onChange(
                value === "LIBRARY" ? { ...own, libraryRules: true } : own,
              );
            }}
          />
          {followed ? (
            <p className="text-xs text-muted-foreground">
              {t("fileTags.libraryRulesHelp")}
            </p>
          ) : null}
        </div>
      );
    if (followed) return source;
    return (
      <div className="space-y-4">
        {source}
        <fieldset className="space-y-2">
          <legend className="mb-2 font-medium">
            {codec
              ? t("fileTags.allowedCodecs")
              : t("fileTags.allowedContainers")}
          </legend>
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
            {choices.map(({ value, label }) => (
              <CheckboxField
                key={value}
                id={`lifecycle-file-tag-${codec ? "codec" : "container"}-${value}`}
                size="compact"
                label={label}
                checked={selected.includes(value)}
                onCheckedChange={(checked) => {
                  const next =
                    checked === true
                      ? [...selected, value]
                      : selected.filter((entry) => entry !== value);
                  onChange(
                    codec
                      ? { ...parameters, codecs: next }
                      : { ...parameters, containers: next },
                  );
                }}
              />
            ))}
          </div>
          {parameters.kind === "UNSUPPORTED_AUDIO_CODEC" ? (
            <SingleSelectField
              id="lifecycle-file-tag-audio-tracks"
              label={t("fileTags.audioTracks")}
              options={[
                { value: "PRIMARY", label: t("fileTags.primaryTrack") },
                { value: "ANY", label: t("fileTags.anyTrack") },
              ]}
              value={parameters.tracks}
              required
              onValueChange={(tracks) => {
                if (tracks === "PRIMARY" || tracks === "ANY")
                  onChange({ ...parameters, tracks });
              }}
            />
          ) : null}
        </fieldset>
      </div>
    );
  }

  const medium = parameters.kind === "MISSING_MEDIUM" ? parameters : undefined;
  return (
    <div className="grid gap-4 sm:grid-cols-2">
      <SingleSelectField
        id="lifecycle-file-tag-min-resolution"
        label={t("fileTags.minimumResolution")}
        options={
          medium
            ? FILE_TAG_RESOLUTION_CHOICES
            : [
                { value: "none", label: t("label.none") },
                ...LOW_QUALITY_RESOLUTION_CHOICES,
              ]
        }
        value={parameters.minResolution || "none"}
        required={Boolean(medium)}
        onValueChange={(value) =>
          onChange({
            ...parameters,
            minResolution: value === "none" ? "" : value,
          })
        }
      />
      {medium ? (
        <SingleSelectField
          id="lifecycle-file-tag-max-resolution"
          label={t("fileTags.maximumResolution")}
          options={FILE_TAG_RESOLUTION_CHOICES}
          value={medium.maxResolution}
          required
          onValueChange={(maxResolution) =>
            onChange({ ...medium, maxResolution })
          }
        />
      ) : null}
      <TemplateNumber
        id="min-bitrate"
        label={t("fileTags.minimumVideoBitrate")}
        value={parameters.minMbps}
        onChange={(minMbps) => onChange({ ...parameters, minMbps })}
      />
      {medium ? (
        <TemplateNumber
          id="max-bitrate"
          label={t("fileTags.maximumVideoBitrate")}
          value={medium.maxMbps}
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
  onChange,
}: {
  id: string;
  label: string;
  value: string;
  onChange: (value: string) => void;
}) {
  const inputId = `lifecycle-file-tag-${id}`;
  return (
    <div className="space-y-2">
      <Label htmlFor={inputId}>{label}</Label>
      <Input
        id={inputId}
        type="number"
        min={0.001}
        step={0.001}
        inputMode="decimal"
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  );
}
