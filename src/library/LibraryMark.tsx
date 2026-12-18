import { shelfFor } from "./model";
import { useLibrary } from "./store";

export function LibraryMark({ path }: { path: string }) {
  const item = useLibrary().get(path);
  if (!item?.member.value) return null;
  const shelf = shelfFor(item.kind);
  return (
    <span
      aria-label={shelf}
      title={shelf}
      className="cg-btn-primary inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full font-serif text-[13px] font-bold italic"
    >
      {shelf[0]}
    </span>
  );
}
