package artemis

import (
	"crypto/ecdh"
	"encoding/json"
	"encoding/pem"
	"os"
	"testing"
)

// TestWriteDBSealVector writes a box sealed to the key [7; 32] for the agent's
// cross-language test (agent src/dbseal_go_vector.json), when asked:
// ARTEMIS_DBSEAL_VECTOR=<path> go test -run TestWriteDBSealVector.
// With ARTEMIS_DBSEAL_KEM=<path of the agent's src/dbseal_test_kem.pem> the box
// is a hybrid one (src/dbseal_go_vector_hybrid.json).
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
	to := AgentKey{Point: key.PublicKey().Bytes()}
	if kem := os.Getenv("ARTEMIS_DBSEAL_KEM"); kem != "" {
		text, err := os.ReadFile(kem)
		if err != nil {
			t.Fatal(err)
		}
		block, _ := pem.Decode(text)
		if block == nil || len(block.Bytes) != 2400 {
			t.Fatal("not an ML-KEM-768 key")
		}
		// FIPS 203 keeps the public key inside the decapsulation key.
		to.KEM = block.Bytes[1152:2336]
	}
	box, err := SealForAgent("s3cret;pw", to, "demo-shop-dev/orders-db")
	if err != nil {
		t.Fatal(err)
	}
	data, _ := json.Marshal(box)
	if err := os.WriteFile(path, data, 0o644); err != nil {
		t.Fatal(err)
	}
}
