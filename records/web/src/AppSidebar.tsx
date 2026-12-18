import { ChevronRight, FlaskConical } from "lucide-react";
import { useEffect, useState } from "react";
import { Collapsible, CollapsibleContent, CollapsibleTrigger } from "@/components/ui/collapsible";
import {
  Sidebar,
  SidebarContent,
  SidebarGroup,
  SidebarGroupContent,
  SidebarHeader,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarMenuSub,
  SidebarMenuSubButton,
  SidebarMenuSubItem,
  SidebarRail,
  useSidebar,
} from "@/components/ui/sidebar";
import { hrefOf, isLeafGroup, NAV, type NavGroup, type NavPage } from "./nav";

export function AppSidebar({ activeGroup, activePage }: { activeGroup: NavGroup; activePage: NavPage }) {
  const { isMobile, setOpenMobile } = useSidebar();
  // On phones the menu is a drawer: close it when a page is picked, or it keeps covering the content.
  const close = () => {
    if (isMobile) setOpenMobile(false);
  };
  return (
    <Sidebar collapsible="icon" aria-label="Records center menu">
      <SidebarHeader>
        <SidebarMenu>
          <SidebarMenuItem>
            <SidebarMenuButton size="lg" asChild tooltip="Pinshuo records center">
              <a href="#/overview" onClick={close}>
                <span className="flex aspect-square size-8 items-center justify-center rounded-lg bg-sidebar-primary text-sidebar-primary-foreground">
                  <FlaskConical className="size-4" aria-hidden="true" />
                </span>
                <span className="grid flex-1 text-left leading-tight">
                  <span className="truncate font-semibold">Pinshuo records center</span>
                  <span className="truncate text-xs text-muted-foreground">Pinshuo Records</span>
                </span>
              </a>
            </SidebarMenuButton>
          </SidebarMenuItem>
        </SidebarMenu>
      </SidebarHeader>
      <SidebarContent>
        <SidebarGroup>
          <SidebarGroupContent>
            <SidebarMenu>
              {NAV.map((group) =>
                isLeafGroup(group) ? (
                  <LeafItem key={group.id} group={group} active={activePage.id === group.pages[0]!.id} onNavigate={close} />
                ) : (
                  <BranchItem
                    key={group.id}
                    group={group}
                    activePage={activePage}
                    containsActive={activeGroup.id === group.id}
                    onNavigate={close}
                  />
                ),
              )}
            </SidebarMenu>
          </SidebarGroupContent>
        </SidebarGroup>
      </SidebarContent>
      <SidebarRail />
    </Sidebar>
  );
}

function LeafItem({ group, active, onNavigate }: { group: NavGroup; active: boolean; onNavigate: () => void }) {
  const Icon = group.icon;
  return (
    <SidebarMenuItem>
      <SidebarMenuButton asChild isActive={active} tooltip={group.title}>
        <a href={hrefOf(group.pages[0]!)} aria-current={active ? "page" : undefined} onClick={onNavigate}>
          <Icon aria-hidden="true" />
          <span>{group.title}</span>
        </a>
      </SidebarMenuButton>
    </SidebarMenuItem>
  );
}

function BranchItem({
  group,
  activePage,
  containsActive,
  onNavigate,
}: {
  group: NavGroup;
  activePage: NavPage;
  containsActive: boolean;
  onNavigate: () => void;
}) {
  const Icon = group.icon;
  const [open, setOpen] = useState(containsActive);
  // When a page in this group is reached from elsewhere (breadcrumb, address bar, browser back), expand the group automatically.
  useEffect(() => {
    if (containsActive) setOpen(true);
  }, [containsActive]);
  return (
    <Collapsible asChild open={open} onOpenChange={setOpen} className="group/collapsible">
      <SidebarMenuItem>
        <CollapsibleTrigger asChild>
          <SidebarMenuButton tooltip={group.title} isActive={containsActive && !open}>
            <Icon aria-hidden="true" />
            <span>{group.title}</span>
            <ChevronRight
              className="ml-auto transition-transform duration-200 group-data-[state=open]/collapsible:rotate-90"
              aria-hidden="true"
            />
          </SidebarMenuButton>
        </CollapsibleTrigger>
        <CollapsibleContent>
          <SidebarMenuSub>
            {group.pages.map((page) => {
              const active = page.id === activePage.id;
              return (
                <SidebarMenuSubItem key={page.id}>
                  <SidebarMenuSubButton asChild isActive={active}>
                    <a href={hrefOf(page)} aria-current={active ? "page" : undefined} onClick={onNavigate}>
                      <span>{page.title}</span>
                    </a>
                  </SidebarMenuSubButton>
                </SidebarMenuSubItem>
              );
            })}
          </SidebarMenuSub>
        </CollapsibleContent>
      </SidebarMenuItem>
    </Collapsible>
  );
}
