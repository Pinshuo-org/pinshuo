import { Languages, Monitor, Moon, Sun, type LucideIcon } from "lucide-react";
import { LOCALES, useI18n, type MessageKey } from "./i18n";
import { SidebarMenu, SidebarMenuButton, SidebarMenuItem } from "@/components/ui/sidebar";
import { useTheme, type ThemePref } from "./theme";

const THEMES: Array<{ value: ThemePref; labelKey: MessageKey; icon: LucideIcon }> = [
  { value: "system", labelKey: "theme.system", icon: Monitor },
  { value: "light", labelKey: "theme.light", icon: Sun },
  { value: "dark", labelKey: "theme.dark", icon: Moon },
];

/**
 * Theme and language choices at the foot of the menu.
 * Expanded: two segmented controls. Collapsed to the icon rail: one button for each, which steps to the next choice.
 */
export function AppearanceControls() {
  const { t, locale, setLocale } = useI18n();
  const { pref, setPref } = useTheme();

  const themeIndex = THEMES.findIndex((x) => x.value === pref);
  const currentTheme = THEMES[themeIndex]!;
  const nextTheme = THEMES[(themeIndex + 1) % THEMES.length]!;
  const currentLocale = LOCALES.find((l) => l.value === locale)!;
  const nextLocale = LOCALES[(LOCALES.indexOf(currentLocale) + 1) % LOCALES.length]!;
  const ThemeIcon = currentTheme.icon;

  const themeStep = t("appearance.themeNow", { current: t(currentTheme.labelKey), next: t(nextTheme.labelKey) });
  const localeStep = t("appearance.languageNow", { current: currentLocale.label, next: nextLocale.label });

  return (
    <>
      <div className="appearance" role="group" aria-label={t("appearance.title")}>
        <div className="appearance-row">
          <span className="appearance-label" id="appearance-theme">
            {t("appearance.theme")}
          </span>
          <div className="range range--menu" role="group" aria-labelledby="appearance-theme">
            {THEMES.map(({ value, labelKey, icon: Icon }) => (
              <button key={value} type="button" aria-pressed={pref === value} onClick={() => setPref(value)}>
                <Icon aria-hidden="true" />
                {t(labelKey)}
              </button>
            ))}
          </div>
        </div>
        <div className="appearance-row">
          <span className="appearance-label" id="appearance-language">
            {t("appearance.language")}
          </span>
          <div className="range range--menu" role="group" aria-labelledby="appearance-language">
            {LOCALES.map((l) => (
              // `lang` lets screen readers pronounce each name in its own language.
              <button key={l.value} type="button" lang={l.htmlLang} aria-pressed={locale === l.value} onClick={() => setLocale(l.value)}>
                {l.label}
              </button>
            ))}
          </div>
        </div>
      </div>
      <SidebarMenu className="hidden group-data-[collapsible=icon]:flex">
        <SidebarMenuItem>
          <SidebarMenuButton tooltip={themeStep} aria-label={themeStep} onClick={() => setPref(nextTheme.value)}>
            <ThemeIcon aria-hidden="true" />
            <span>{t("appearance.theme")}</span>
          </SidebarMenuButton>
        </SidebarMenuItem>
        <SidebarMenuItem>
          <SidebarMenuButton tooltip={localeStep} aria-label={localeStep} onClick={() => setLocale(nextLocale.value)}>
            <Languages aria-hidden="true" />
            <span>{t("appearance.language")}</span>
          </SidebarMenuButton>
        </SidebarMenuItem>
      </SidebarMenu>
    </>
  );
}
