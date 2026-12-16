package httpapi

import (
	"bytes"
	"encoding/json"
	"net/http"
	"strconv"
)

func writeJSONError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]string{"error": message})
}

func writeJSON(writer http.ResponseWriter, request *http.Request, status int, payload any) {
	var encoded bytes.Buffer
	encoder := json.NewEncoder(&encoded)
	encoder.SetEscapeHTML(false)
	err := encoder.Encode(payload)
	body := encoded.Bytes()
	if err != nil {
		status = http.StatusInternalServerError
		body = []byte(`{"error":"response serialization failed"}` + "\n")
	}
	writer.Header().Set("Content-Type", "application/json")
	writer.Header().Set("Content-Length", strconv.Itoa(len(body)))
	writer.WriteHeader(status)
	if request.Method != http.MethodHead {
		_, _ = writer.Write(body)
	}
}

func writeMethodNotAllowed(writer http.ResponseWriter, methods string) {
	writer.Header().Set("Allow", methods)
	writeJSONError(writer, http.StatusMethodNotAllowed, "Method not allowed")
}
