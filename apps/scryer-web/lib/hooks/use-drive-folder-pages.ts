import * as React from "react";
import { useClient } from "urql";

import { driveFoldersQuery, driveSharedDrivesQuery } from "@/lib/graphql/drive";
import {
  type DriveEntry,
  driveListingAnswered,
  driveListingAsked,
} from "@/lib/utils/drive";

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
  const [listing, setListing] = React.useState(() =>
    driveListingAsked(null, null),
  );
  // An answer for a place already left changes nothing.
  const ticket = React.useRef(0);

  const read = React.useCallback(
    async (pageToken: string | null) => {
      const mine = ++ticket.current;
      setListing((current) => driveListingAsked(current, pageToken));
      const result = await client
        .query<PageData>(
          parentId === null ? driveSharedDrivesQuery : driveFoldersQuery,
          parentId === null ? { pageToken } : { parentId, pageToken },
          { requestPolicy: "network-only" },
        )
        .toPromise();
      if (mine !== ticket.current) return;
      const drives = result.data?.driveSharedDrives;
      const folders = result.data?.driveFolders;
      const items = parentId === null ? drives?.drives : folders?.folders;
      const nextPageToken =
        (parentId === null ? drives : folders)?.nextPageToken ?? null;
      setListing((current) =>
        driveListingAnswered(
          current,
          result.error || !items ? null : { items, nextPageToken },
          result.error,
        ),
      );
    },
    [client, parentId],
  );

  React.useEffect(() => {
    void read(null);
    return () => {
      ticket.current += 1;
    };
  }, [read]);

  const loadMore = () => void read(listing.nextPageToken);
  const retry = () => void read(listing.askedToken);
  return { ...listing, loadMore, retry };
}
