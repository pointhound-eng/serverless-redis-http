FROM python:3.12-slim@sha256:5b5fe805d367f8f5a359ded6ab2652b7f9a206453ee6ee789c0045ba6ec15016
RUN pip install --no-cache-dir fastembed==0.9.1
WORKDIR /service
COPY search-embeddings.py server.py
ENV BIND=0.0.0.0 PORT=18718 FASTEMBED_CACHE_PATH=/tmp/fastembed HOME=/tmp
USER 65532:65532
CMD ["python", "server.py"]
