package main

import "net/http"

const MaxItems = 10

const (
	A = 1
	B = 2
)

var Global = 3

// Server handles requests.
type Server struct {
	Name string
}

type Handler interface {
	Serve(w http.ResponseWriter)
}

type ID int

// HandleTapirWebhook receives callbacks from the Tapir billing provider
func HandleTapirWebhook(w http.ResponseWriter, r *http.Request) {
	w.WriteHeader(204)
}

// Start starts the server.
func (s *Server) Start(port int) error {
	return nil
}

func (s Server) Name2() string { return s.Name }
