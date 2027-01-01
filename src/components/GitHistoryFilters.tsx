import { Popover } from "@base-ui/react/popover";
import { Select } from "@base-ui/react/select";
import { useEffect, useState } from "react";
import { errorMessage } from "../core/bridge";
import { readGitHistoryAuthors } from "../git/git";
import type { GitHistoryAuthor, HistoryFilters, HistoryPeriod } from "../types/gitHistory";
import { Icon, IconButton } from "./ui";

const periods: { value: HistoryPeriod; label: string }[] = [
  { value: "", label: "All dates" },
  { value: "hour", label: "Last hour" },
  { value: "day", label: "Last 24 hours" },
  { value: "threeDays", label: "Last 3 days" },
  { value: "week", label: "Last week" },
  { value: "month", label: "Last month" },
  { value: "threeMonths", label: "Last 3 months" },
];

const inputClass =
  "min-w-0 w-full rounded-[3px] bg-input-border border border-transparent focus:border-focus outline-none px-2 py-1 text-foreground";
const buttonClass = "flex items-center min-w-0 gap-1 rounded-[3px] px-1 h-6 hover:bg-hover";

function authorKey(author: GitHistoryAuthor) {
  return JSON.stringify([author.name, author.email]);
}

function AuthorPicker({
  repository,
  head,
  selected,
  onChange,
}: Readonly<{
  repository: string;
  head: string | null;
  selected: GitHistoryAuthor[];
  onChange: (authors: GitHistoryAuthor[]) => void;
}>) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [cache, setCache] = useState<{ head: string; items: GitHistoryAuthor[] } | null>(null);
  const authors = cache && cache.head === head ? cache.items : null;
  const [error, setError] = useState("");
  useEffect(() => {
    if (!open || authors || !head) {
      return;
    }
    let cancelled = false;
    void readGitHistoryAuthors(repository, head)
      .then((items) => {
        if (!cancelled) {
          setCache({ head, items });
        }
      })
      .catch((reason) => {
        if (!cancelled) {
          setError(errorMessage(reason));
        }
      });
    return () => {
      cancelled = true;
    };
  }, [open, authors, repository, head]);
  const selectedKeys = new Set(selected.map(authorKey));
  const term = query.trim().toLowerCase();
  const matches = open
    ? authors?.filter(({ name, email }) => (name + " " + email).toLowerCase().includes(term))
    : null;

  return (
    <Popover.Root
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        setQuery("");
        setError("");
      }}
    >
      <Popover.Trigger
        className={buttonClass}
        disabled={!head && !selected.length}
        title={selected.map((a) => a.name + " <" + a.email + ">").join(", ") || "Filter by author"}
      >
        <Icon name="person" />
        <span className="truncate">
          {selected.length ? "Author (" + selected.length + ")" : "Author"}
        </span>
        <Icon name="chevron-down" />
      </Popover.Trigger>
      <Popover.Portal>
        <Popover.Positioner className="z-90" align="start" sideOffset={4} collisionPadding={8}>
          <Popover.Popup className="flex flex-col gap-1 w-[280px] max-w-[var(--available-width)] max-h-[min(360px,var(--available-height))] p-2 bg-widget border border-strong text-foreground rounded-[4px] shadow-lg text-[12px] outline-none">
            <Popover.Title className="sr-only">Filter by author</Popover.Title>
            <div className="relative flex items-center">
              <input
                type="search"
                className={inputClass}
                placeholder="Find author or email"
                aria-label="Find author or email"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
            <div className="min-h-0 overflow-auto">
              {error && <p role="alert">{error}</p>}
              {!error && !authors && head && <p role="status">Loading authors...</p>}
              {matches?.length === 0 && <p role="status">No matching authors</p>}
              {matches?.map((author) => {
                const key = authorKey(author);
                const checked = selectedKeys.has(key);
                return (
                  <label
                    key={key}
                    className="flex items-center cursor-pointer gap-2 px-1 py-1 rounded-[3px] hover:bg-hover"
                  >
                    <input
                      type="checkbox"
                      className="size-[13px] shrink-0"
                      checked={checked}
                      onChange={() =>
                        onChange(
                          checked
                            ? selected.filter((item) => authorKey(item) !== key)
                            : [...selected, author],
                        )
                      }
                    />
                    <span className="truncate shrink-0 max-w-[75%]" title={author.name}>
                      {author.name || "Unknown author"}
                    </span>
                    <span className="truncate text-muted text-[11px]" title={author.email}>
                      {author.email}
                    </span>
                  </label>
                );
              })}
            </div>
          </Popover.Popup>
        </Popover.Positioner>
      </Popover.Portal>
    </Popover.Root>
  );
}

export function GitHistoryFilters({
  repository,
  head,
  filters,
  onChange,
}: Readonly<{
  repository: string;
  head: string | null;
  filters: HistoryFilters;
  onChange: (filters: HistoryFilters) => void;
}>) {
  const [input, setInput] = useState("");
  useEffect(() => {
    const text = input.trim();
    if (text === filters.text) {
      return;
    }
    const timer = setTimeout(() => onChange({ ...filters, text }), 200);
    return () => clearTimeout(timer);
  }, [input, filters, onChange]);
  const active = Boolean(input || filters.text || filters.authors.length || filters.period);
  return (
    <div className="flex flex-col shrink-0 gap-1 px-2 py-1 border-b border-panel text-[12px]">
      <div className="relative flex items-center">
        <input
          type="search"
          className={inputClass}
          placeholder="Search commits or hash"
          aria-label="Search commits or hash"
          value={input}
          onChange={(event) => setInput(event.target.value)}
        />
      </div>
      <div className="flex items-center gap-1">
        <AuthorPicker
          repository={repository}
          head={head}
          selected={filters.authors}
          onChange={(authors) => onChange({ ...filters, authors })}
        />
        <Select.Root<HistoryPeriod>
          items={periods}
          value={filters.period}
          onValueChange={(period) => onChange({ ...filters, period: period ?? "" })}
        >
          <Select.Trigger className={buttonClass} title="Filter by date">
            <Icon name="calendar" />
            <Select.Value className="truncate" />
            <Icon name="chevron-down" />
          </Select.Trigger>
          <Select.Portal>
            <Select.Positioner
              className="z-90"
              align="start"
              alignItemWithTrigger={false}
              sideOffset={4}
              collisionPadding={8}
            >
              <Select.Popup className="min-w-[var(--anchor-width)] max-h-[var(--available-height)] overflow-y-auto p-1 bg-widget border border-strong text-foreground rounded-[4px] shadow-lg text-[12px] outline-none">
                {periods.map(({ value, label }) => (
                  <Select.Item
                    key={value}
                    value={value}
                    className="flex items-center gap-2 h-6 px-2 rounded-[3px] cursor-pointer outline-none data-highlighted:bg-hover"
                  >
                    <Select.ItemText>{label}</Select.ItemText>
                    <Select.ItemIndicator className="ml-auto">
                      <Icon name="check" />
                    </Select.ItemIndicator>
                  </Select.Item>
                ))}
              </Select.Popup>
            </Select.Positioner>
          </Select.Portal>
        </Select.Root>
        <IconButton
          icon="clear-all"
          label="Clear all"
          disabled={!active}
          className="ml-auto shrink-0 disabled:opacity-40"
          onClick={() => {
            setInput("");
            onChange({ text: "", authors: [], period: "" });
          }}
        />
      </div>
    </div>
  );
}
