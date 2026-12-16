package artemis

import (
	"crypto/ecdh"
	"encoding/json"
	"os"
	"testing"
)

// TestWriteDBSealVector writes a box sealed to the key [7; 32] for the agent's
// cross-language test (agent src/dbseal_go_vector.json), when asked:
// ARTEMIS_DBSEAL_VECTOR=<path> go test -run TestWriteDBSealVector.
func TestWriteDBSealVector(t *testing.T) {
	path := os.Getenv("ARTEMIS_DBSEAL_VECTOR")
	if path == "" {
		t.Skip("ARTEMIS_DBSEAL_VECTOR not set")
	}
	scalar := make([]byte, 32)
	for i := range scalar {
		scalar[i] = 7
	}
	key, err := ecdh.P256().NewPrivateKey(scalar)
	if err != nil {
		t.Fatal(err)
	}
	box, err := SealForAgent("s3cret;pw", key.PublicKey().Bytes(), "demo-shop-dev/orders-db")
	if err != nil {
		t.Fatal(err)
	}
	data, _ := json.Marshal(box)
	if err := os.WriteFile(path, data, 0o644); err != nil {
		t.Fatal(err)
	}
}
