// Command interop-check asks the Go reference implementation to read what this repository
// writes, and prints the answer as one record per line so a shell script can assert on it.
//
// It is not part of the cargo workspace and nothing in the build depends on it: it exists so
// the claim "Gate can read our export and our database" is a command with an exit code
// instead of a paragraph in a document. scripts/interop-check.sh builds the fixtures with
// the `interop_export` and `interop_sqlite` examples, runs both modes, and diffs the output.
//
// Two modes:
//
//	import <file>   manager.ImportFromFile on an export bundle, then the ImportSummary
//	read <db>       storage.NewSQLStorage + manager.New on a Gate SQLite file, then records
//
// Output is tab separated. The first field names the record kind and the second identifies
// it; the rest are `key=value` fields in a fixed order. Values are escaped, so a record never
// spans two lines and never contains a tab.
package main

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"sort"
	"strconv"
	"strings"

	"github.com/andreisugu/gate-stonyperms/manager"
	"github.com/andreisugu/gate-stonyperms/model"
	"github.com/andreisugu/gate-stonyperms/storage"
)

// tablePrefix is the prefix this repository's SQLite backend writes, and Gate's default.
const tablePrefix = "stonyperms_"

// maxUsers caps the user listing. The fixture holds one user; this only needs to be larger.
const maxUsers = 1000

const usage = `usage: interop-check <mode> <path>

  import <file>   import an export bundle with Gate's manager.ImportFromFile
                  and print the summary
  read <db>       open a SQLite file with Gate's storage.NewSQLStorage,
                  then print the groups, tracks, and users it holds`

func main() {
	if err := run(os.Args[1:]); err != nil {
		fmt.Fprintf(os.Stderr, "interop-check: %v\n", err)
		os.Exit(1)
	}
}

func run(args []string) error {
	if len(args) != 2 {
		return errors.New(usage)
	}
	switch args[0] {
	case "import":
		return runImport(args[1])
	case "read":
		return runRead(args[1])
	default:
		return fmt.Errorf("unknown mode %q\n\n%s", args[0], usage)
	}
}

// runImport feeds a bundle to Gate's importer and prints what it loaded.
//
// The document lands in a throwaway JSON store: the fixture is written by this repository,
// so the store must not contribute records of its own to what is asserted. ImportFromFile
// resolves the file name inside the manager's export directory, which is why the directory
// is set from the path rather than assumed.
func runImport(path string) error {
	abs, err := filepath.Abs(path)
	if err != nil {
		return err
	}
	if _, err := os.Stat(abs); err != nil {
		return fmt.Errorf("export file: %w", err)
	}

	scratch, err := os.MkdirTemp("", "stonyperms-interop-import-")
	if err != nil {
		return err
	}
	defer func() { _ = os.RemoveAll(scratch) }()

	store, err := storage.NewJSONStorage(scratch)
	if err != nil {
		return fmt.Errorf("storage.NewJSONStorage: %w", err)
	}
	mgr, err := manager.New(store)
	if err != nil {
		return fmt.Errorf("manager.New: %w", err)
	}
	defer mgr.Close()
	mgr.SetExportDir(filepath.Dir(abs))

	summary, err := mgr.ImportFromFile(filepath.Base(abs), true, "interop-check")
	if err != nil {
		return fmt.Errorf("manager.ImportFromFile: %w", err)
	}

	emit("summary",
		fmt.Sprintf("groups=%d", summary.Groups),
		fmt.Sprintf("tracks=%d", summary.Tracks),
		fmt.Sprintf("users=%d", summary.Users),
		fmt.Sprintf("replaced=%t", summary.Replaced),
	)
	// Reported but deliberately not asserted: the revision is Gate's internal counter.
	emit("revision", fmt.Sprintf("%d", summary.Revision))
	return nil
}

// runRead opens the database with Gate's own SQL storage and prints what it loads.
//
// NewSQLStorage runs Gate's migration and only seeds its canonical rows when the groups
// table is empty, so a fixture database with no `default` group is read back exactly as
// written and every printed record is one this repository wrote.
func runRead(path string) error {
	abs, err := filepath.Abs(path)
	if err != nil {
		return err
	}
	if _, err := os.Stat(abs); err != nil {
		return fmt.Errorf("database: %w", err)
	}

	store, err := storage.NewSQLStorage(storage.SQLConfig{
		Type:        "sqlite",
		File:        abs,
		TablePrefix: tablePrefix,
	})
	if err != nil {
		return fmt.Errorf("storage.NewSQLStorage: %w", err)
	}
	mgr, err := manager.New(store)
	if err != nil {
		// manager.New takes ownership only once it succeeds.
		_ = store.Close()
		return fmt.Errorf("manager.New: %w", err)
	}
	defer mgr.Close()

	printHeld(mgr)
	return nil
}

// printHeld writes every group, track, and user the manager holds.
func printHeld(mgr *manager.Manager) {
	groups := mgr.GetGroups()
	sort.SliceStable(groups, func(i, j int) bool { return groups[i].Name < groups[j].Name })
	for _, group := range groups {
		printGroup(group)
	}

	tracks := mgr.GetTracks()
	sort.SliceStable(tracks, func(i, j int) bool { return tracks[i].Name < tracks[j].Name })
	for _, track := range tracks {
		emit("track", escape(track.Name), "groups="+escape(strings.Join(track.Groups, ",")))
	}

	users, _, _ := mgr.ListUsers("", 0, maxUsers)
	sort.SliceStable(users, func(i, j int) bool { return users[i].UUID.String() < users[j].UUID.String() })
	for _, user := range users {
		emit("user", user.UUID.String(),
			"username="+escape(user.Username),
			"primaryGroup="+escape(user.PrimaryGroup),
		)
	}
}

// printGroup writes one record per group and one per child record, in stored order.
func printGroup(group *model.Group) {
	name := escape(group.Name)
	emit("group", name,
		fmt.Sprintf("weight=%d", group.Weight),
		"displayName="+escape(group.DisplayName),
	)
	for _, node := range group.Nodes {
		emit("group.node", name, escape(node.Key)+"="+strconv.FormatBool(node.Value))
	}
	for _, parent := range group.Parents {
		emit("group.parent", name, escape(parent.Group))
	}
	for _, key := range sortedKeys(group.Meta) {
		emit("group.meta", name, escape(key)+"="+escape(group.Meta[key]))
	}
	for _, entry := range group.MetaEntries {
		fields := []string{"group.metaEntry", name,
			escape(entry.Key) + "=" + escape(entry.Value),
			fmt.Sprintf("priority=%d", entry.Priority),
		}
		emit(append(fields, contextFields(entry.Contexts)...)...)
	}
	for _, prefix := range group.Prefixes {
		fields := []string{"group.prefix", name,
			fmt.Sprintf("priority=%d", prefix.Priority),
			"value=" + escape(prefix.Value),
		}
		emit(append(fields, contextFields(prefix.Contexts)...)...)
	}
}

// contextFields renders contexts as sorted `context.<key>=<value>` fields.
func contextFields(contexts map[string]string) []string {
	keys := sortedKeys(contexts)
	fields := make([]string, 0, len(keys))
	for _, key := range keys {
		fields = append(fields, "context."+escape(key)+"="+escape(contexts[key]))
	}
	return fields
}

func sortedKeys(haystack map[string]string) []string {
	keys := make([]string, 0, len(haystack))
	for key := range haystack {
		keys = append(keys, key)
	}
	sort.Strings(keys)
	return keys
}

// emit writes one tab-separated record.
func emit(fields ...string) {
	fmt.Println(strings.Join(fields, "\t"))
}

// escape keeps a value on one line and free of separators. The backslash is replaced first
// so an escape introduced below can never be reread as part of the original value.
func escape(value string) string {
	return strings.NewReplacer(
		"\\", "\\\\",
		"\t", "\\t",
		"\r", "\\r",
		"\n", "\\n",
	).Replace(value)
}
