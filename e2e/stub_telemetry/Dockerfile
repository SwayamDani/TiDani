FROM python:3.12-slim
RUN pip install --no-cache-dir "fastapi==0.136.1" "uvicorn==0.40.0" "brotli==1.1.0"
WORKDIR /app
COPY e2e/stub_telemetry/app.py .
EXPOSE 9100
CMD ["uvicorn", "app:app", "--host", "0.0.0.0", "--port", "9100"]
