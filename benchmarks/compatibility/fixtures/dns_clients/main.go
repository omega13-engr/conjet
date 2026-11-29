package main

import (
	"context"
	"errors"
	"fmt"
	"log"
	"net"
	"net/http"
	"os"
	"strconv"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/health"
	pb "google.golang.org/grpc/health/grpc_health_v1"
	"google.golang.org/grpc/status"
)

func serve() error {
	listener, err := net.Listen("tcp4", ":8081")
	if err != nil {
		return err
	}
	httpListener, err := net.Listen("tcp4", ":8080")
	if err != nil {
		listener.Close()
		return err
	}
	server := grpc.NewServer()
	status := health.NewServer()
	status.SetServingStatus("neutral-dns-fixture", pb.HealthCheckResponse_SERVING)
	pb.RegisterHealthServer(server, status)
	mux := http.NewServeMux()
	mux.HandleFunc("/echo", func(w http.ResponseWriter, r *http.Request) {
		index, err := strconv.Atoi(r.URL.Query().Get("index"))
		if err != nil || index < 0 || index >= 100 {
			http.Error(w, "bad index", http.StatusBadRequest)
			return
		}
		fmt.Fprintf(w, "neutral-dns:%d\n", index)
	})
	httpServer := &http.Server{Handler: mux, ReadHeaderTimeout: 3 * time.Second}
	go func() {
		if err := httpServer.Serve(httpListener); !errors.Is(err, http.ErrServerClosed) {
			log.Print(err)
			server.Stop()
		}
	}()
	fmt.Println("ready")
	defer httpServer.Close()
	return server.Serve(listener)
}

func client(host, expected string) error {
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	addresses, err := net.DefaultResolver.LookupHost(ctx, host)
	if err != nil {
		return err
	}
	if len(addresses) != 1 || addresses[0] != expected {
		return fmt.Errorf("unexpected resolver result: %v", addresses)
	}
	connection, err := grpc.NewClient("dns:///"+host+":8081",
		grpc.WithTransportCredentials(insecure.NewCredentials()))
	if err != nil {
		return err
	}
	defer connection.Close()
	healthClient := pb.NewHealthClient(connection)
	for i := 0; i < 100; i++ {
		check, err := healthClient.Check(ctx, &pb.HealthCheckRequest{Service: "neutral-dns-fixture"})
		if err != nil {
			return err
		}
		if check.Status != pb.HealthCheckResponse_SERVING {
			return fmt.Errorf("request %d returned %v", i, check.Status)
		}
		time.Sleep(20 * time.Millisecond)
	}
	unknown, err := healthClient.Check(ctx, &pb.HealthCheckRequest{Service: "missing-fixture-service"})
	if status.Code(err) != codes.NotFound || unknown != nil {
		return fmt.Errorf("missing grpc health got response %v and error %v", unknown, err)
	}
	fmt.Println("grpc=100;dns=verified")
	return nil
}

func main() {
	log.SetFlags(0)
	log.SetOutput(os.Stderr)
	var err error
	switch {
	case len(os.Args) == 2 && os.Args[1] == "serve":
		err = serve()
	case len(os.Args) == 4 && os.Args[1] == "client":
		err = client(os.Args[2], os.Args[3])
	default:
		err = errors.New("usage: probe serve or probe client HOST EXPECTED_IPV4")
	}
	if err != nil {
		log.Fatal(err)
	}
}
