FROM python:3.12-slim
RUN pip install --no-cache-dir "fastapi==0.136.1" "uvicorn==0.40.0"
WORKDIR /app
COPY e2e/stub_llm/app.py .
EXPOSE 9000
CMD ["uvicorn", "app:app", "--host", "0.0.0.0", "--port", "9000"]
