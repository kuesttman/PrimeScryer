import { SettingsAcquisitionSourcesContainer } from "@/components/containers/settings/settings-acquisition-sources-container";
import { SettingsSourceListContainer } from "@/components/containers/settings/settings-source-list-container";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useTranslate } from "@/lib/context/translate-context";

const TAB_CLASS =
  "min-h-11 rounded-none border-b-2 border-transparent py-3 text-sm whitespace-normal data-[state=active]:border-primary data-[state=active]:bg-transparent data-[state=active]:text-foreground data-[state=active]:shadow-none";

/** The list of every source, and the screen of the linked indexers. */
export function SettingsSourcesContainer({
  canManageCatalogSettings,
}: {
  canManageCatalogSettings: boolean;
}) {
  const t = useTranslate();
  return (
    <Tabs defaultValue="all" className="min-w-0">
      <TabsList
        aria-label={t("settings.sources")}
        className="mb-2 flex h-auto flex-wrap justify-start rounded-none border-b bg-transparent p-0"
      >
        <TabsTrigger className={TAB_CLASS} value="all">
          {t("sourceList.all")}
        </TabsTrigger>
        <TabsTrigger className={TAB_CLASS} value="linked">
          {t("sourceList.linked")}
        </TabsTrigger>
      </TabsList>
      <TabsContent value="all">
        <SettingsSourceListContainer
          canManageCatalogSettings={canManageCatalogSettings}
        />
      </TabsContent>
      <TabsContent value="linked" className="space-y-3">
        <p className="max-w-prose text-sm text-muted-foreground">
          {t("sourceList.linkedNote")}
        </p>
        <SettingsAcquisitionSourcesContainer
          canCreate={canManageCatalogSettings}
        />
      </TabsContent>
    </Tabs>
  );
}
