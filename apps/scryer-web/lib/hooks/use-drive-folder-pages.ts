import * as React from "react";
import { useClient } from "urql";

import { useTranslate } from "@/lib/context/translate-context";
import { driveFoldersQuery, driveSharedDrivesQuery } from "@/lib/graphql/drive";
import { userFacingGraphQlErrorMessage } from "@/lib/graphql/error-message";
import { appendDrivePage, type DriveEntry } from "@/lib/utils/drive";

type DrivePages = {
  items: DriveEntry[];
  nextPageToken: string | null;
  loading: boolean;
  error: string | null;
};

const LOADING: DrivePages = {
  items: [],
  nextPageToken: null,
  loading: true,
  error: null,
};

type PageData = {
  driveSharedDrives?: {
    drives: DriveEntry[];
    nextPageToken: string | null;
  };
  driveFolders?: { folders: DriveEntry[]; nextPageToken: string | null };
};

/**
 * The entries of one place in Drive, a page at a time: the shared drives when
 * `parentId` is null, otherwise the folders inside it. Google is asked only
 * when a place is opened or a further page is wanted.
 */
export function useDriveFolderPages(parentId: string | null) {
  const client = useClient();
  const t = useTranslate();
  const [pages, setPages] = React.useState<DrivePages>(LOADING);
  // An answer for a place already left changes nothing.
  const ticket = React.useRef(0);

  const read = React.useCallback(
    async (pageToken: string | null) => {
      const mine = ++ticket.current;
      setPages((current) =>
        pageToken ? { ...current, loading: true, error: null } : { ...LOADING },
      );
      const result = await client
        .query<PageData>(
          parentId === null ? driveSharedDrivesQuery : driveFoldersQuery,
          parentId === null ? { pageToken } : { parentId, pageToken },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (mine !== ticket.current) return;
      const items =
        parentId === null
          ? result.data?.driveSharedDrives?.drives
          : result.data?.driveFolders?.folders;
      if (result.error || !items) {
        setPages((current) => ({
          ...current,
          loading: false,
          error: userFacingGraphQlErrorMessage(
            result.error,
            t("drive.picker.loadError"),
            t,
          ),
        }));
        return;
      }
      const next =
        (parentId === null
          ? result.data?.driveSharedDrives?.nextPageToken
          : result.data?.driveFolders?.nextPageToken) ?? null;
      setPages((current) => ({
        items: appendDrivePage(pageToken ? current.items : [], items),
        nextPageToken: next,
        loading: false,
        error: null,
      }));
    },
    [client, parentId, t],
  );

  React.useEffect(() => {
    void read(null);
    return () => {
      ticket.current += 1;
    };
  }, [read]);

  const loadMore = () => void read(pages.nextPageToken);
  const retry = () =>
    void read(pages.items.length > 0 ? pages.nextPageToken : null);
  return { ...pages, loadMore, retry };
}
